//! `Appwrite\Auth\JobsSecret`: the HMAC secret the jobs service uses to sign
//! callbacks to `/v1/jobs/event`.
//!
//! | PHP | Rust |
//! |---|---|
//! | `JobsSecret::isInsecure()` | [`is_insecure`] |
//! | `JobsSecret::resolve()` | [`resolve`] |
//! | `JobsSecret::verify()` | [`verify`] |
//!
//! Empty values and the public [`PLACEHOLDER`] are never treated as configured:
//! verification fails closed, so a known default cannot authenticate. The
//! digest matches `OpenRuntimes\Orchestrator\Callback\Signature`: `sha256=`
//! followed by the lowercase hex HMAC-SHA256 of the body.

use crate::{hash_equals, scrypt::hmac_sha256, token};

/// The public value shipped in the sample environment.
pub const PLACEHOLDER: &str = "your-secret-key";

/// `JobsSecret::isInsecure()`: absent, empty, or the public placeholder.
#[must_use]
pub fn is_insecure(secret: Option<&str>) -> bool {
    matches!(secret, None | Some("") | Some(PLACEHOLDER))
}

/// `JobsSecret::resolve()`: the configured secret, or a fresh 256-character token
/// when the configured one is unusable.
///
/// # Panics
///
/// When the operating system cannot provide random bytes, where PHP's
/// `random_bytes()` throws.
#[must_use]
pub fn resolve(secret: &str) -> String {
    if is_insecure(Some(secret)) { token::token(token::TOKEN_LENGTH) } else { secret.to_owned() }
}

/// The `sha256=` signature of `body`, or `None` when `secret` is unusable.
#[must_use]
pub fn sign(body: &[u8], secret: &str) -> Option<String> {
    if is_insecure(Some(secret)) {
        return None;
    }
    Some(format!("sha256={}", token::hex(&hmac_sha256(secret.as_bytes(), &[body]))))
}

/// `JobsSecret::verify()`: check a `sha256=<hex>` signature in constant time.
/// A missing, empty or placeholder secret, or an empty signature, never passes.
#[must_use]
pub fn verify(body: &[u8], signature: &str, secret: Option<&str>) -> bool {
    let Some(secret) = secret else { return false };
    if signature.is_empty() {
        return false;
    }
    sign(body, secret).is_some_and(|expected| hash_equals(expected.as_bytes(), signature.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::{PLACEHOLDER, is_insecure, resolve, sign, verify};

    /// RFC 4231, test case 2.
    #[test]
    fn signature_matches_hmac_sha256() {
        assert_eq!(
            sign(b"what do ya want for nothing?", "Jefe").as_deref(),
            Some("sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
    }

    /// RFC 4231, test case 6: a key longer than the SHA-256 block is hashed first.
    #[test]
    fn long_keys_are_hashed() {
        let body = b"Test Using Larger Than Block-Size Key - Hash Key First";
        let digest = crate::scrypt::hmac_sha256(&[0xaa; 131], &[body]);
        assert_eq!(crate::token::hex(&digest), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    #[test]
    fn verification_is_constant_time_and_fails_closed() {
        let body = b"{}";
        let signature = sign(body, "configured").expect("signature");
        assert!(verify(body, &signature, Some("configured")));
        assert!(!verify(body, &signature, Some("other")));
        assert!(!verify(b"{\"a\":1}", &signature, Some("configured")));
        assert!(!verify(body, "", Some("configured")));
        assert!(!verify(body, &signature, None));
        assert!(!verify(body, &signature, Some("")));
        assert!(!verify(body, &signature, Some(PLACEHOLDER)));
        assert_eq!(sign(body, ""), None);
        assert_eq!(sign(body, PLACEHOLDER), None);
    }

    #[test]
    fn insecure_values_are_replaced_by_a_token() {
        assert!(is_insecure(None));
        assert!(is_insecure(Some("")));
        assert!(is_insecure(Some(PLACEHOLDER)));
        assert!(!is_insecure(Some("configured")));
        assert_eq!(resolve("configured"), "configured");
        let generated = resolve("");
        assert_eq!(generated.len(), 256);
        assert!(generated.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(resolve(""), generated);
    }
}
