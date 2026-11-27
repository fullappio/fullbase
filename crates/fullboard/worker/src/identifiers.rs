//! Identifier generation and the validation rules behind the public `$id`
//! parameters.
//!
//! Generation is `Utopia\Database\ID::unique()`'s shape in this deployment: a
//! microsecond clock prefix plus random hex, never a secret. Validation mirrors
//! `Utopia\Database\Validator\{UID,Key,CustomId,KeywordId,ProjectId}` so every
//! route can answer with the reference's "not a valid identifier" instead of
//! accepting a value the reference rejects.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

use worker::Result;

/// `Database::MAX_UID_DEFAULT_LENGTH`: the longest custom ID, key or cursor.
pub const MAX_UID_LENGTH: usize = 36;

/// `CustomId::UNIQUE`: the keyword that asks the server to generate an ID.
pub const UNIQUE: &str = "unique()";

/// The parenthesized keywords the reference resolves on the caller's behalf.
pub const KEYWORDS: [&str; 2] = ["current()", "recent()"];

/// The system attributes `Key` refuses as a custom ID (`$` values are only
/// accepted by the internal-attribute variant).
pub const RESERVED: [&str; 5] = ["$id", "$createdAt", "$updatedAt", "$permissions", "$collection"];

pub fn mutation_token() -> Result<String> {
    random_hex::<16>()
}

pub fn random_hex<const SIZE: usize>() -> Result<String> {
    let mut bytes = [0; SIZE];
    getrandom::fill(&mut bytes).map_err(|error| worker::Error::RustError(error.to_string()))?;
    let mut id = String::with_capacity(2 * SIZE);
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("String writes cannot fail");
    }
    Ok(id)
}

/// `Id::unique()`: a unique, unguessable-enough identifier for a resource.
///
/// The prefix is the current microsecond clock, kept strictly increasing within
/// the isolate; the last seven hex characters (28 random bits) separate
/// identifiers created in the same microsecond across isolates. Treat it as an
/// identifier, never as a secret.
pub fn unique() -> Result<String> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let clock = now_millis().saturating_mul(1_000);
    // uniqid() gives microseconds since the epoch. Keep the cached clock at
    // least one microsecond ahead so two identifiers never share a prefix even
    // when the platform clock stands still for a millisecond.
    let previous = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(clock.max(last.saturating_add(1))))
        .unwrap_or(clock);
    let micros = clock.max(previous.saturating_add(1));
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let padding = random_hex::<4>()?;
    Ok(format!("{seconds:08x}{fraction:05x}{}", &padding[..7]))
}

/// Milliseconds since the epoch from the Workers clock (`Date.now()`).
#[cfg(not(test))]
fn now_millis() -> u64 {
    worker::Date::now().as_millis()
}

/// Host unit tests have no JavaScript `Date`; they read the system clock so
/// [`unique`] keeps its real shape and monotonicity there.
#[cfg(test)]
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// `UID::isValid()`: 1 to 36 characters of `A-Z a-z 0-9 . - _`, not starting
/// with `.`, `-` or `_`. The allowed characters are ASCII, so the byte length
/// is the `mb_strlen()` the reference measures.
pub fn is_uid(value: &str) -> bool {
    value.len() <= MAX_UID_LENGTH
        && value.as_bytes().first().is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// `CustomId::isValid()`: the `unique()` keyword or a [`is_uid`].
pub fn is_custom_id(value: &str) -> bool {
    value == UNIQUE || is_uid(value)
}

/// `ProjectId::isValid()`: `unique()` or 1 to 36 characters of `a-z 0-9 -`,
/// starting with a letter or a digit. The reference `/^[a-z0-9][a-z0-9-]*$/`
/// also matches before one final newline; that PCRE behaviour is kept.
pub fn is_project_id(value: &str) -> bool {
    if value == UNIQUE {
        return true;
    }
    let matched = value.strip_suffix('\n').unwrap_or(value);
    value.len() <= MAX_UID_LENGTH
        && matched.as_bytes().first().is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && matched.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// `KeywordId::isValid()`: the keyword itself (for example `current()` or
/// `recent()`) or a [`is_uid`]. A bare `current` is a valid UID; only the
/// parenthesized form is the keyword.
pub fn is_keyword_id(keyword: &str, value: &str) -> bool {
    value == keyword || is_uid(value)
}

/// A name that cannot be used as a custom ID because it addresses the server
/// (`unique()`, `current()`, `recent()`) or a system attribute.
pub fn is_reserved(value: &str) -> bool {
    value == UNIQUE || KEYWORDS.contains(&value) || RESERVED.contains(&value)
}

/// Resolve a custom `$id` parameter: `unique()` asks for a generated ID, a
/// valid UID is kept, and anything else is `None` (the caller answers 400).
pub fn custom_id(value: &str) -> Result<Option<String>> {
    if value == UNIQUE {
        return unique().map(Some);
    }
    Ok(is_uid(value).then(|| value.to_owned()))
}

/// Resolve an optional `$id` parameter: a missing value or `unique()` is
/// generated, a valid UID is kept, and anything else is `None`.
pub fn id(value: Option<&str>) -> Result<Option<String>> {
    match value {
        None | Some(UNIQUE) => unique().map(Some),
        Some(value) if is_uid(value) => Ok(Some(value.to_owned())),
        Some(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        KEYWORDS, MAX_UID_LENGTH, RESERVED, UNIQUE, custom_id, id, is_custom_id, is_keyword_id, is_project_id,
        is_reserved, is_uid, unique,
    };

    #[test]
    fn unique_ids_are_twenty_lowercase_hex_and_distinct() {
        let first = unique().unwrap();
        let second = unique().unwrap();
        assert_eq!(first.len(), 20);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_ne!(first, second);
    }

    #[test]
    fn uids_accept_the_reference_alphabet() {
        assert!(is_uid("a"));
        assert!(is_uid("abc-1.2_3"));
        assert!(is_uid("0abc"));
        assert!(is_uid(&"x".repeat(MAX_UID_LENGTH)));
        assert!(!is_uid(""));
        assert!(!is_uid(&"x".repeat(MAX_UID_LENGTH + 1)));
        assert!(!is_uid("_abc") && !is_uid(".abc") && !is_uid("-abc"));
        assert!(!is_uid("a b") && !is_uid("a/b") && !is_uid("é") && !is_uid("$id"));
        assert!(!is_uid("current()"));
    }

    #[test]
    fn custom_ids_accept_unique_and_reject_keywords_and_reserved_names() {
        assert!(is_custom_id(UNIQUE));
        assert!(is_custom_id("socialAccountForYoutubeSubscribe"));
        assert!(!is_custom_id("unique)"));
        for keyword in KEYWORDS {
            assert!(!is_custom_id(keyword), "{keyword} is not a custom ID");
            assert!(is_reserved(keyword));
        }
        assert!(is_reserved(UNIQUE));
        for reserved in RESERVED {
            assert!(!is_custom_id(reserved), "{reserved} is not a custom ID");
            assert!(is_reserved(reserved));
        }
        assert!(!is_reserved("abc"));
    }

    #[test]
    fn project_ids_are_lowercase_with_hyphens() {
        assert!(is_project_id(UNIQUE));
        assert!(is_project_id("a"));
        assert!(is_project_id("0-abc"));
        assert!(is_project_id("my-project"));
        assert!(!is_project_id(""));
        assert!(!is_project_id("-abc"));
        assert!(!is_project_id("My-Project"));
        assert!(!is_project_id("my_project"));
        assert!(!is_project_id("my.project"));
        // PCRE's `$` also matches before one final newline.
        assert!(is_project_id("my-project\n"));
        assert!(!is_project_id("my-project\n\n"));
        assert!(!is_project_id(&"a".repeat(MAX_UID_LENGTH + 1)));
    }

    #[test]
    fn keyword_ids_accept_the_keyword_or_a_uid() {
        assert!(is_keyword_id("recent()", "recent()"));
        assert!(is_keyword_id("recent()", "abc"));
        assert!(is_keyword_id("recent()", "recent"));
        assert!(!is_keyword_id("recent()", "recent()x"));
    }

    #[test]
    fn resolving_ids_generates_only_for_unique_or_missing() {
        assert_eq!(custom_id("abc").unwrap().as_deref(), Some("abc"));
        let generated = custom_id(UNIQUE).unwrap().unwrap();
        assert_eq!(generated.len(), 20);
        assert_eq!(custom_id("-abc").unwrap(), None);
        assert_eq!(id(None).unwrap().unwrap().len(), 20);
        assert_eq!(id(Some(UNIQUE)).unwrap().unwrap().len(), 20);
        assert_eq!(id(Some("abc")).unwrap().as_deref(), Some("abc"));
        assert_eq!(id(Some("a b")).unwrap(), None);
    }
}
