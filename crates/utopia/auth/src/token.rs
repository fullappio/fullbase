//! `Utopia\Auth\Proofs\Token` and `Utopia\Auth\Proofs\Code`, plus the byte helpers
//! token proofs are built from: lowercase hex, unpadded base64url, and a
//! constant-time comparison ([`crate::hash_equals`]).
//!
//! | PHP | Rust |
//! |---|---|
//! | `Token::__construct($length)`, `generate()` | [`token`] |
//! | `Code::__construct($length)`, `generate()` | [`code`] |
//! | `bin2hex()` | [`hex`] |
//! | `hex2bin()` | [`unhex`] |
//! | `PKCE::base64UrlEncode()`, `base64UrlDecode()` | [`base64_url_encode`], [`base64_url_decode`] |
//!
//! `Token::generate()` draws `max(1, ceil($length / 2))` random bytes, hex-encodes
//! them, and cuts the string to `$length`: an odd length discards one hex digit.
//! `Code::generate()` draws one uniform digit per position; [`code`] uses
//! rejection sampling so every digit has the same probability.
//!
//! [`base64_url_decode`] is the reference's strict decoder after its `strtr()`:
//! both alphabets are accepted (`+`/`/` survive the translation, `-`/`_` become
//! them), `\t`, `\n`, `\r` and spaces are skipped, and padding is validated
//! (`Zg` and `Zg==` decode, `Zg=` and `Z=g=` do not).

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

/// `base64UrlDecode()`: `base64_decode(strtr($value, '-_', '+/'), true)`.
///
/// Both alphabets decode, as in the reference: `strtr()` rewrites `-` and `_`
/// but leaves `+` and `/` alone. PHP's strict decoder skips `\t`, `\n`, `\r`
/// and spaces, and fails on anything else, on data after padding, on a lone
/// final character, and on padding that does not complete the final quartet.
#[must_use]
pub fn base64_url_decode(value: &str) -> Option<Vec<u8>> {
    /// `base64_reverse_table` for the characters the reference's `strtr()` can
    /// leave: the standard alphabet.
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }

    let mut decoded = Vec::with_capacity(value.len() / 4 * 3 + 3);
    let mut quartet = [0u8; 4];
    let mut filled = 0;
    let mut padding = 0usize;
    for byte in value.bytes() {
        if matches!(byte, b'\t' | b'\n' | b'\r' | b' ') {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            continue;
        }
        let digit = digit(byte)?;
        // `=` only pads the end of the string: more data after it is invalid.
        if padding > 0 {
            return None;
        }
        quartet[filled] = digit;
        filled += 1;
        if filled == 4 {
            decoded.push(quartet[0] << 2 | quartet[1] >> 4);
            decoded.push(quartet[1] << 4 | quartet[2] >> 2);
            decoded.push(quartet[2] << 6 | quartet[3]);
            filled = 0;
        }
    }
    match filled {
        // A single leftover character carries six bits, not a byte.
        1 => return None,
        2 => decoded.push(quartet[0] << 2 | quartet[1] >> 4),
        3 => {
            decoded.push(quartet[0] << 2 | quartet[1] >> 4);
            decoded.push(quartet[1] << 4 | quartet[2] >> 2);
        }
        _ => {}
    }
    if padding > 0 && (padding > 2 || (filled + padding) % 4 != 0) {
        return None;
    }
    Some(decoded)
}

/// `hex2bin()`: the bytes of a hexadecimal string, either case, or `None` where
/// PHP returns `false` (an odd length or a non-hexadecimal character).
#[must_use]
pub fn unhex(value: &str) -> Option<Vec<u8>> {
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    bytes.chunks_exact(2).map(|pair| Some((digit(pair[0])? << 4) | digit(pair[1])?)).collect()
}

#[cfg(test)]
mod tests {
    use super::{base64_url_decode, base64_url_encode, code, hex, token, unhex};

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
    }

    /// `base64_decode(strtr($value, '-_', '+/'), true)`: both alphabets decode,
    /// PHP's whitespace is skipped, and padding must complete the final quartet.
    #[test]
    fn base64url_decode_is_php_strict() {
        // The standard alphabet survives the reference's translation.
        assert_eq!(base64_url_decode("+/8").as_deref(), Some(&[0xfb, 0xff][..]));
        assert_eq!(base64_url_decode("-_8").as_deref(), Some(&[0xfb, 0xff][..]));
        // PHP's strict decoder skips exactly these four bytes.
        assert_eq!(base64_url_decode(" Z g ==").as_deref(), Some(&b"f"[..]));
        assert_eq!(base64_url_decode("Zg\t=\r\n=").as_deref(), Some(&b"f"[..]));
        assert_eq!(base64_url_decode("Zg\x0b=="), None);
        // Padding rules: 'Zg', 'Zg==', 'Zm8=', 'Zm8' decode; bad padding does not.
        assert_eq!(base64_url_decode("Zg").as_deref(), Some(&b"f"[..]));
        assert_eq!(base64_url_decode("Zg==").as_deref(), Some(&b"f"[..]));
        assert_eq!(base64_url_decode("Zg="), None);
        assert_eq!(base64_url_decode("Zm8=").as_deref(), Some(&b"fo"[..]));
        assert_eq!(base64_url_decode("Zm8").as_deref(), Some(&b"fo"[..]));
        assert_eq!(base64_url_decode("Z"), None);
        assert_eq!(base64_url_decode("Zg==="), None);
        assert_eq!(base64_url_decode("===="), None);
        assert_eq!(base64_url_decode("=="), None);
        assert_eq!(base64_url_decode(""), Some(Vec::new()));
        // Data after padding, and characters outside the alphabet.
        assert_eq!(base64_url_decode("Zg==AA"), None);
        assert_eq!(base64_url_decode("Z=g="), None);
        assert_eq!(base64_url_decode("Zg!"), None);
        assert_eq!(base64_url_decode("Zé"), None);
    }

    /// The reference is `php-std`'s port of `base64_decode()`, so both
    /// decoders must agree on every input here.
    #[test]
    fn base64url_decode_matches_php_base64_decode() {
        let cases = [
            "", "Zg", "Zg=", "Zg==", "Zg===", "Zm8", "Zm8=", "Zm9v", "Zm9vYg==", "Zm9vYmE=", "Zm9vYmFy",
            " Z g ==", "Zg\t=", "Zg\n=", "Zg\r=", "Zg\x0b==", "Z=g=", "Zg==AA", "Zg!", "Zé", "Z", "=", "==",
            "====", "AA", "AAA", "AAAA", "AAAAA", "////", "++++", "____", "----", "-_-_", "+/+/",
        ];
        for case in cases {
            let translated: Vec<u8> =
                case.bytes().map(|byte| match byte { b'-' => b'+', b'_' => b'/', other => other }).collect();
            let php = php_std::encoding::base64_decode(&translated, true);
            assert_eq!(base64_url_decode(case), php, "{case:?}");
        }
    }

    #[test]
    fn unhex_is_php_hex2bin() {
        assert_eq!(unhex("").as_deref(), Some(&b""[..]));
        assert_eq!(unhex("0001abff").as_deref(), Some(&[0, 1, 0xab, 0xff][..]));
        assert_eq!(unhex("ABcd").as_deref(), Some(&[0xab, 0xcd][..]));
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("0g"), None);
        assert_eq!(unhex("éé"), None);
        assert_eq!(unhex("0001abf"), None);
        // `hex` and `unhex` are inverses over arbitrary bytes.
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex(&bytes)), Some(bytes));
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
