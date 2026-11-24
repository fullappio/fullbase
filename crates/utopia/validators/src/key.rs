//! The identifiers Appwrite accepts: `Utopia\Database\Validator\Key` and `UID`, and the
//! validators built on them (`CustomId`, `KeywordId`, `CompoundUID`, `ProjectId`).
//!
//! PHP measures them with `mb_strlen()` and matches them with byte patterns, so the checks
//! here work on bytes as PHP does once it has a string: a value that is not a string is
//! refused by every validator in this module.

use crate::chars;
use crate::decimal;

/// `Database::MAX_UID_DEFAULT_LENGTH`: the longest id, key or cursor.
pub const MAX_UID_LENGTH: i64 = 36;

/// `CustomId::UNIQUE`: the id that asks the server to generate one.
pub const UNIQUE: &[u8] = b"unique()";

/// The internal attributes `Key` accepts when it allows them (`Document::ID`,
/// `Document::CREATED_AT`, `Document::UPDATED_AT`).
pub const INTERNAL_KEYS: [&[u8]; 3] = [b"$id", b"$createdAt", b"$updatedAt"];

/// `Key::getDescription()` for `max_length`, appended to `out`.
///
/// PHP: `new Key($allowInternal, $maxLength)`.
pub fn key_description(max_length: i64, out: &mut Vec<u8>) {
    out.extend_from_slice(b"Parameter must contain at most ");
    decimal(max_length, out);
    out.extend_from_slice(
        b" chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char",
    );
}

/// A key: 1 to `max_length` characters of `A-Z a-z 0-9 . - _`, not starting with `.`, `-` or
/// `_`. With `allow_internal`, `$id`, `$createdAt` and `$updatedAt` are accepted as they are.
///
/// PHP: `Key::isValid()`.
pub fn key(allow_internal: bool, max_length: i64, value: &[u8]) -> bool {
    if value.is_empty() {
        return false;
    }

    match value[0] {
        b'_' | b'.' | b'-' => return false,
        b'$' => {
            return allow_internal && INTERNAL_KEYS.contains(&value);
        }
        _ => {}
    }

    value.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && chars(value) <= max_length
}

/// `Key::isValid()` for a value that is not a string: `Key` refuses it.
///
/// PHP: `Key::isValid()`.
pub fn key_input(allow_internal: bool, max_length: i64, value: crate::Input<'_>) -> bool {
    match value {
        crate::Input::Str(s) => key(allow_internal, max_length, s),
        _ => false,
    }
}

/// `UID::getDescription()` for `max_length`, appended to `out`.
///
/// PHP: `new UID($maxLength)`.
pub fn uid_description(max_length: i64, out: &mut Vec<u8>) {
    out.extend_from_slice(b"UID must contain at most ");
    decimal(max_length, out);
    out.extend_from_slice(
        b" chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore",
    );
}

/// A `UID`: a [`key`] that does not allow internal attributes.
///
/// PHP: `UID::isValid()`.
pub fn uid(max_length: i64, value: &[u8]) -> bool {
    key(false, max_length, value)
}

/// [`uid`] of a value that is not a string.
///
/// PHP: `UID::isValid()`.
pub fn uid_input(max_length: i64, value: crate::Input<'_>) -> bool {
    key_input(false, max_length, value)
}

/// A `CustomId`: the keyword [`UNIQUE`] or a [`uid`].
///
/// PHP: `CustomId::isValid()`.
pub fn custom_id(max_length: i64, value: &[u8]) -> bool {
    value == UNIQUE || key(false, max_length, value)
}

/// A `KeywordId`: `keyword` itself or a [`uid`].
///
/// PHP: `KeywordId::isValid()`.
pub fn keyword_id(keyword: &[u8], max_length: i64, value: &[u8]) -> bool {
    value == keyword || key(false, max_length, value)
}

/// `KeywordId::getDescription()`, the UID description followed by the keyword, appended to
/// `out`.
///
/// PHP: `KeywordId::getDescription()`.
pub fn keyword_id_description(keyword: &[u8], max_length: i64, out: &mut Vec<u8>) {
    uid_description(max_length, out);
    out.extend_from_slice(b". Can also be the keyword ");
    out.extend_from_slice(keyword);
}

/// `ProjectId::getDescription()` for `max_length`, appended to `out`.
///
/// PHP: `new ProjectId($maxLength)`.
pub fn project_id_description(max_length: i64, out: &mut Vec<u8>) {
    out.extend_from_slice(b"Project IDs must contain at most ");
    decimal(max_length, out);
    out.extend_from_slice(b" chars. Valid chars are a-z, 0-9, and hyphen. Can't start with a special char.");
}

/// A project id: [`UNIQUE`] or 1 to `max_length` characters of `a-z 0-9 -`, starting with a
/// letter or a digit.
///
/// PHP: `ProjectId::isValid()` (`/^[a-z0-9][a-z0-9-]*$/`).
pub fn project_id(max_length: i64, value: &[u8]) -> bool {
    if value == UNIQUE {
        return true;
    }
    // `$` in `/^[a-z0-9][a-z0-9-]*$/` (no `D`) also matches before one final newline.
    let matched = value.strip_suffix(b"\n").unwrap_or(value);
    let Some((first, rest)) = matched.split_first() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && rest.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && chars(value) <= max_length
}

/// `CompoundUID::getDescription()`.
pub const COMPOUND_UID_DESCRIPTION: &str = "Must consist of multiple UIDs separated by a colon. Each UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, and underscore. Can't start with a special char.";

/// A compound uid: two or more [`uid`]s separated by `:`; an empty part is not a uid.
///
/// PHP: `CompoundUID::isValid()`.
pub fn compound_uid(value: &[u8]) -> bool {
    let mut parts = 0;
    for part in value.split(|byte| *byte == b':') {
        parts += 1;
        if !uid(MAX_UID_LENGTH, part) {
            return false;
        }
    }
    parts >= 2
}

/// `CompoundUID::parse()`: the parts a compound uid is split into.
///
/// PHP: `CompoundUID::parse()`.
pub fn compound_uid_parts(value: &[u8]) -> Vec<&[u8]> {
    value.split(|byte| *byte == b':').collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn described(describe: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        describe(&mut out);
        out
    }

    #[test]
    fn keys() {
        assert!(key(false, 36, b"abc-1.2_3"));
        assert!(key(false, 36, b"0abc"));
        assert!(!key(false, 36, b""));
        assert!(!key(false, 36, b"_abc") && !key(false, 36, b".abc") && !key(false, 36, b"-abc"));
        assert!(!key(false, 36, b"a b") && !key(false, 36, b"a/b") && !key(false, 36, "é".as_bytes()));
        assert!(!key(false, 36, b"$id"));
        assert!(key(true, 36, b"$id") && key(true, 36, b"$createdAt") && key(true, 36, b"$updatedAt"));
        assert!(!key(true, 36, b"$sequence") && !key(true, 36, b"$permissions"));
        // `mb_strlen()`, not `strlen()`: 40 characters, 80 bytes.
        assert!(!key(false, 36, "é".repeat(40).as_bytes()));
        assert!(uid(36, b"a.b-c_d"));
        assert_eq!(
            described(|out| key_description(36, out)),
            b"Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char"
        );
        assert_eq!(
            described(|out| uid_description(36, out)),
            b"UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore"
        );
    }

    #[test]
    fn custom_and_keyword_ids() {
        assert!(custom_id(36, b"unique()") && custom_id(36, b"unique") && custom_id(36, b"asdasdasdas"));
        assert!(!custom_id(36, b"unique)") && !custom_id(36, b"else()") && !custom_id(36, b"_asdasdasdas"));
        assert!(custom_id(36, b"socialAccountForYoutubeSubscribe"));
        assert!(!custom_id(36, b"socialAccountForYoutubeAndRestSubscribers"));
        let keyword = b"recent()";
        assert!(keyword_id(keyword, 36, keyword) && keyword_id(keyword, 36, b"abc"));
        assert!(keyword_id(keyword, 36, b"recent"));
        assert!(!keyword_id(keyword, 36, b"recent()x"));
        assert_eq!(
            described(|out| keyword_id_description(keyword, 36, out)),
            b"UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore. Can also be the keyword recent()"
        );
    }

    #[test]
    fn project_ids() {
        assert!(project_id(36, b"unique()"));
        assert!(project_id(36, b"a") && project_id(36, b"0-abc") && project_id(36, b"my-project"));
        assert!(!project_id(36, b"") && !project_id(36, b"-abc") && !project_id(36, b"My-Project"));
        assert!(!project_id(36, b"my_project") && !project_id(36, b"my.project"));
        // PCRE's `$` also matches before one final newline.
        assert!(project_id(36, b"my-project\n") && !project_id(36, b"my-project\n\n"));
        assert!(!project_id(3, b"abcd"));
        assert_eq!(
            described(|out| project_id_description(36, out)),
            b"Project IDs must contain at most 36 chars. Valid chars are a-z, 0-9, and hyphen. Can't start with a special char."
        );
    }

    #[test]
    fn compound_uids() {
        assert!(compound_uid(b"a:b"));
        assert!(compound_uid(b"a.b-c_d:0:xyz"));
        assert!(!compound_uid(b"a"));
        assert!(!compound_uid(b"a:"));
        assert!(!compound_uid(b":a"));
        assert!(!compound_uid(b"a:b c"));
        assert_eq!(compound_uid_parts(b"a:b:c"), [b"a".as_slice(), b"b", b"c"]);
    }
}
