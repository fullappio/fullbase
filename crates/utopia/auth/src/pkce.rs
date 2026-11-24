//! Proof Key for Code Exchange (RFC 7636), as `Appwrite\Auth\OAuth2\PKCE` builds
//! it: a verifier of 64 random bytes in unpadded base64url (86 characters) and
//! its S256 challenge, the unpadded base64url of the SHA-256 of the verifier's
//! ASCII bytes.
//!
//! The reference encrypts the verifier into the OAuth2 `state` when it leaves
//! the server; this crate only produces and checks the two public values, so a
//! caller keeps the verifier server-side (the Worker seals it in D1). The
//! `plain` method is not exposed: the challenge is always hashed.

use sha2::{Digest, Sha256};

use crate::{hash_equals, random_bytes, token::base64_url_encode};

/// The random bytes behind a verifier: 64, as `PKCE::getPKCEVerifier()` draws.
pub const VERIFIER_BYTES: usize = 64;

/// RFC 7636 §4.1's minimum verifier length.
pub const VERIFIER_MIN_LENGTH: usize = 43;

/// RFC 7636 §4.1's maximum verifier length.
pub const VERIFIER_MAX_LENGTH: usize = 128;

/// `PKCE::getPKCEVerifier()`: `base64UrlEncode(random_bytes(64))`, 86 characters.
#[must_use]
pub fn verifier() -> String {
    base64_url_encode(&random_bytes(VERIFIER_BYTES))
}

/// `PKCE::getPKCEChallenge()`: `base64UrlEncode(hash('sha256', $verifier, true))`.
#[must_use]
pub fn challenge(verifier: &str) -> String {
    base64_url_encode(&Sha256::digest(verifier.as_bytes()))
}

/// RFC 7636 §4.1: 43 to 128 characters from the unreserved set.
#[must_use]
pub fn valid_verifier(verifier: &str) -> bool {
    (VERIFIER_MIN_LENGTH..=VERIFIER_MAX_LENGTH).contains(&verifier.len())
        && verifier.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
}

/// Whether `verifier` is the preimage of `challenge`, in constant time.
#[must_use]
pub fn verify(verifier: &str, challenge: &str) -> bool {
    hash_equals(challenge.as_bytes(), self::challenge(verifier).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{VERIFIER_BYTES, challenge, valid_verifier, verifier, verify};

    /// RFC 7636 Appendix B.
    #[test]
    fn rfc_7636_appendix_b() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(valid_verifier(verifier));
        assert_eq!(super::challenge(verifier), challenge);
        assert!(verify(verifier, challenge));
        assert!(!verify("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl", challenge));
    }

    #[test]
    fn generated_verifiers_are_rfc_7636_values() {
        for _ in 0..16 {
            let verifier = verifier();
            // 64 bytes is 86 unpadded base64url characters.
            assert_eq!(verifier.len(), 86);
            assert!(verifier.len() >= super::VERIFIER_MIN_LENGTH);
            assert!(valid_verifier(&verifier));
            let challenge = challenge(&verifier);
            assert_eq!(challenge.len(), 43);
            assert!(verify(&verifier, &challenge));
        }
        assert_ne!(verifier(), verifier());
    }

    #[test]
    fn verifier_validation_matches_rfc_7636() {
        assert!(!valid_verifier(""));
        assert!(!valid_verifier(&"a".repeat(42)));
        assert!(valid_verifier(&"a".repeat(43)));
        assert!(valid_verifier(&"a".repeat(128)));
        assert!(!valid_verifier(&"a".repeat(129)));
        assert!(!valid_verifier(&format!("{}+", "a".repeat(42))));
        assert!(valid_verifier(&"a-._~".repeat(9)));
        assert!(!valid_verifier(&format!("{}/", "a".repeat(42))));
    }

    #[test]
    fn verifier_bytes_are_the_reference_size() {
        assert_eq!(VERIFIER_BYTES, 64);
    }
}
