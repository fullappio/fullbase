//! Appwrite's six-digit TOTP (RFC 6238): SHA-1, a 30-second period, a zero
//! epoch, and the exact current code only.
//!
//! | PHP | Rust |
//! |---|---|
//! | `OTPHP\OTP::generateSecret()` in `TOTP::create(null)` | [`generate_secret`] |
//! | `TOTP::create($secret)` secret validation | [`valid_secret`] |
//! | `TOTP::at($timestamp)` | [`at`] |
//! | `Appwrite\Auth\MFA\Challenge\TOTP::step()` | [`verify`] |
//!
//! `generate_secret` is `Base32::encodeUpper(random_bytes(64))`: OTPHP's default
//! 64-byte secret, padded by ParagonIE's encoder to 104 characters (one `=`
//! after 103 symbols). Existing unpadded secrets stay valid: decoding accepts
//! both forms and any case.

use data_encoding::{BASE32, BASE32_NOPAD};
use hmac::{Hmac, KeyInit, Mac};
use zeroize::Zeroizing;

const PERIOD_SECONDS: u64 = 30;
const PERIOD_MS: u64 = PERIOD_SECONDS * 1_000;
const DIGITS: u32 = 6;

/// `Base32::encodeUpper(random_bytes(64))`, the secret OTPHP generates when
/// `TOTP::create()` is given none.
///
/// Returns `None` when the operating system cannot provide random bytes, where
/// PHP's `random_bytes()` throws.
#[must_use]
pub fn generate_secret() -> Option<String> {
    let mut data = Zeroizing::new([0u8; 64]);
    getrandom::fill(data.as_mut()).ok()?;
    Some(BASE32.encode(data.as_ref()))
}

/// Checks that a secret is a supported, nonempty Base32 value, as
/// `OTP::setSecret()` and `TOTP::at()` require.
#[must_use]
pub fn valid_secret(secret: &str) -> bool {
    decoded(secret).is_some()
}

/// `OTPHP\TOTP::at($timestamp)`: the six-digit code for the step containing
/// `now_ms`. `None` for a secret OTPHP would reject.
#[must_use]
pub fn at(secret: &str, now_ms: u64) -> Option<String> {
    let data = decoded(secret)?;
    Some(code(&data, now_ms / PERIOD_MS))
}

/// `Appwrite\Auth\MFA\Challenge\TOTP::step()`, without the persistence: the
/// step the exact current code belongs to, or `None` when `otp` is not the code
/// for `now_ms` or the secret is invalid.
///
/// The caller must persist and enforce the returned step atomically: a code
/// from an earlier step must never be accepted again.
#[must_use]
pub fn verify(secret: &str, otp: &str, now_ms: u64) -> Option<u64> {
    if otp.len() != DIGITS as usize || !otp.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let data = decoded(secret)?;
    let step = now_ms / PERIOD_MS;
    let expected = code(&data, step);
    crate::hash_equals(expected.as_bytes(), otp.as_bytes()).then_some(step)
}

/// `setSecret()`: `strtoupper(trim($value, '='))`, then ParagonIE's uppercase
/// Base32 decoder, which also accepts padding and nonstandard final lengths.
fn decoded(secret: &str) -> Option<Zeroizing<Vec<u8>>> {
    if secret.len() > 1024 {
        return None;
    }
    let trimmed = secret.trim_matches('=');
    if trimmed.is_empty() {
        return None;
    }
    let trimmed = trimmed.to_ascii_uppercase();
    let mut padded = trimmed.clone();
    let remainder = padded.len() % 8;
    if remainder != 0 {
        padded.extend(std::iter::repeat_n('=', 8 - remainder));
    }
    let decoded = BASE32.decode(padded.as_bytes()).or_else(|_| BASE32_NOPAD.decode(trimmed.as_bytes())).ok()?;
    (!decoded.is_empty()).then_some(Zeroizing::new(decoded))
}

/// `TOTP::generateOTP()` over an already decoded secret.
fn code(secret: &[u8], step: u64) -> String {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(secret).expect("HMAC accepts keys of any size");
    mac.update(&step.to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = (tag[tag.len() - 1] & 0xf) as usize;
    let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().expect("four bytes")) & 0x7fff_ffff;
    format!("{:06}", value % 10u32.pow(DIGITS))
}

#[cfg(test)]
mod tests {
    use super::{at, code, generate_secret, valid_secret, verify};

    /// The ASCII secret of RFC 6238's SHA-1 vectors, in Base32.
    const RFC_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn rfc_6238_sha1_vectors_truncated_to_six_digits() {
        let cases = [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(at(RFC_SECRET, seconds * 1_000).as_deref(), Some(expected), "t={seconds}");
            assert_eq!(verify(RFC_SECRET, expected, seconds * 1_000), Some(seconds / 30));
        }
    }

    #[test]
    fn the_step_matches_php_intdiv_and_hash_equals() {
        // 29.999 s is step 0; 30.000 s is step 1.
        let zero = at(RFC_SECRET, 29_999).expect("code");
        let one = at(RFC_SECRET, 30_000).expect("code");
        assert_ne!(zero, one);
        assert_eq!(verify(RFC_SECRET, &zero, 29_999), Some(0));
        assert_eq!(verify(RFC_SECRET, &zero, 30_000), None);
        assert_eq!(verify(RFC_SECRET, &one, 30_000), Some(1));
        // A code from the next step is not accepted early.
        assert_eq!(verify(RFC_SECRET, &one, 29_999), None);
        // The previous step is never accepted.
        assert_eq!(verify(RFC_SECRET, &zero, 60_000), None);
    }

    #[test]
    fn malformed_otps_are_rejected() {
        for otp in ["", "12345", "1234567", "abcdef", " 12345", "12345 ", "+12345", "١٢٣٤٥٦"] {
            assert_eq!(verify(RFC_SECRET, otp, 59_000), None, "{otp:?}");
        }
    }

    #[test]
    fn generated_secrets_are_otphp_sized_and_padded() {
        for _ in 0..8 {
            let secret = generate_secret().expect("random bytes");
            // 64 bytes -> 103 Base32 symbols -> 104 characters with one '='.
            assert_eq!(secret.len(), 104);
            assert!(secret.ends_with('='));
            assert_eq!(secret.trim_end_matches('=').len(), 103);
            assert!(secret.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'='));
            assert!(valid_secret(&secret));
        }
        assert_ne!(generate_secret(), generate_secret());
    }

    #[test]
    fn secrets_accept_case_and_padding() {
        assert!(valid_secret(RFC_SECRET));
        assert!(valid_secret(&RFC_SECRET.to_ascii_lowercase()));
        assert!(valid_secret(&format!("{}=", RFC_SECRET)));
        assert!(valid_secret(&format!("={}=", RFC_SECRET)));
        assert_eq!(at(&RFC_SECRET.to_ascii_lowercase(), 59_000), at(RFC_SECRET, 59_000));
        assert!(!valid_secret(""));
        assert!(!valid_secret("========"));
        assert!(!valid_secret("not base32!"));
        assert!(!valid_secret(&"A".repeat(1025)));
    }

    #[test]
    fn the_code_is_zero_padded() {
        assert_eq!(code(&[0u8; 20], 0).len(), 6);
        assert!(code(&[0u8; 20], 1).bytes().all(|byte| byte.is_ascii_digit()));
    }

    #[test]
    fn padded_base32_decodes_like_php() {
        // ParagonIE's decoder accepts padding; "foobar" is six bytes.
        let secret = "MZXW6YTBOI======";
        assert!(valid_secret(secret));
        assert!(valid_secret("MZXW6YTBOI"));
        assert_eq!(at(secret, 0), at("MZXW6YTBOI", 0));
    }
}
