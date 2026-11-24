//! `Utopia\Auth\Proofs\Token` and `Utopia\Auth\Proofs\Code`, plus the byte helpers
//! token proofs are built from: lowercase hex, unpadded base64url, and a
//! constant-time comparison ([`crate::hash_equals`]).
//!
//! | PHP | Rust |
//! |---|---|
//! | `Token::__construct($length)`, `generate()` | [`token`] |
//! | `Code::__construct($length)`, `generate()` | [`code`] |
//! | `bin2hex()` | [`hex`] |
//! | `PKCE::base64UrlEncode()`, `base64UrlDecode()` | [`base64_url_encode`], [`base64_url_decode`] |
//!
//! `Token::generate()` draws `max(1, ceil($length / 2))` random bytes, hex-encodes
//! them, and cuts the string to `$length`: an odd length discards one hex digit.
//! `Code::generate()` draws one uniform digit per position; [`code`] uses
//! rejection sampling so every digit has the same probability.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

use crate::random_bytes;

/// `Token`'s default length, in hex characters (128 random bytes).
pub const TOKEN_LENGTH: usize = 256;

/// `Code`'s default length, in digits.
pub const CODE_LENGTH: usize = 6;

/// A token of the next uniform byte that maps cleanly onto a decimal digit.
const UNBIASED_DECADE: u8 = 250;

/// `(new Token($length))->generate()`.
///
/// # Panics
///
/// When `length` is zero, where PHP's `Token` constructor throws, or when the
/// operating system cannot provide random bytes.
#[must_use]
pub fn token(length: usize) -> String {
    assert!(length > 0, "token length must be greater than 0");
    let bytes = random_bytes(length.div_ceil(2).max(1));
    let mut hex = hex(&bytes);
    hex.truncate(length);
    hex
}

/// `(new Code($length))->generate()`: `$length` uniformly random decimal digits.
///
/// # Panics
///
/// When `length` is zero, where PHP's `Code` constructor throws, or when the
/// operating system cannot provide random bytes.
#[must_use]
pub fn code(length: usize) -> String {
    assert!(length > 0, "code length must be greater than 0");
    let mut code = String::with_capacity(length);
    while code.len() < length {
        for byte in random_bytes(32) {
            if byte < UNBIASED_DECADE {
                code.push(char::from(b'0' + byte % 10));
                if code.len() == length {
                    break;
                }
            }
        }
    }
    code
}

/// `bin2hex()`: lowercase hexadecimal, two characters per byte.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut output, "{byte:02x}").expect("String writes cannot fail");
    }
    output
}

/// `base64UrlEncode()`: standard base64 with `+/` as `-_` and no `=`.
#[must_use]
pub fn base64_url_encode(value: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(value)
}

/// `base64UrlDecode()`, also accepting padded input: PHP decodes it after
/// translating `-_` back to `+/`, and its strict decoder accepts `=`.
#[must_use]
pub fn base64_url_decode(value: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(value.trim_end_matches('=')).ok()
}

#[cfg(test)]
mod tests {
    use super::{base64_url_decode, base64_url_encode, code, hex, token};

    #[test]
    fn tokens_are_hex_and_exactly_the_requested_length() {
        for length in [1, 2, 3, 7, 16, 128, 255, 256] {
            let token = token(length);
            assert_eq!(token.len(), length, "length {length}");
            assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        }
    }

    #[test]
    fn tokens_come_from_the_operating_system() {
        assert_ne!(token(64), token(64));
    }

    #[test]
    fn codes_are_decimal_and_exactly_the_requested_length() {
        for length in [1, 6, 8, 32] {
            let code = code(length);
            assert_eq!(code.len(), length, "length {length}");
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        }
        assert_ne!(code(32), code(32));
    }

    #[test]
    fn hex_is_lowercase_bin2hex() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0, 1, 0xab, 0xff]), "0001abff");
    }

    #[test]
    fn base64url_matches_rfc_4648() {
        assert_eq!(base64_url_encode(b""), "");
        assert_eq!(base64_url_encode(b"f"), "Zg");
        assert_eq!(base64_url_encode(b"fo"), "Zm8");
        assert_eq!(base64_url_encode(b"foo"), "Zm9v");
        assert_eq!(base64_url_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64_url_decode("-_8").as_deref(), Some(&[0xfb, 0xff][..]));
        assert_eq!(base64_url_decode("-__8").as_deref(), Some(&[0xfb, 0xff, 0xfc][..]));
        assert_eq!(base64_url_decode("-__!"), None);
        // PHP's strict decoder accepts padding; generated values never carry it.
        assert_eq!(base64_url_decode("Zg==").as_deref(), Some(&b"f"[..]));
    }

    #[test]
    #[should_panic(expected = "token length must be greater than 0")]
    fn zero_length_tokens_are_rejected() {
        let _ = token(0);
    }

    #[test]
    #[should_panic(expected = "code length must be greater than 0")]
    fn zero_length_codes_are_rejected() {
        let _ = code(0);
    }
}
