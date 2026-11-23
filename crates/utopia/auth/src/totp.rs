//! Appwrite's six-digit TOTP with a 30-second time step (RFC 6238).

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use zeroize::Zeroizing;

const PERIOD_MS: u64 = 30_000;

/// Generates a Base32 authenticator secret of the same size as OTPHP.
pub fn generate_secret() -> Option<String> {
    let mut data = Zeroizing::new([0u8; 64]);
    getrandom::fill(data.as_mut()).ok()?;
    Some(BASE32_NOPAD.encode(data.as_ref()))
}

/// Checks that a secret is a supported nonempty Base32 value.
pub fn valid_secret(secret: &str) -> bool {
    decoded(secret).is_some()
}

fn decoded(secret: &str) -> Option<Zeroizing<Vec<u8>>> {
    if secret.len() > 1024 {
        return None;
    }
    let decoded = BASE32_NOPAD.decode(secret.trim_matches('=').to_ascii_uppercase().as_bytes()).ok()?;
    (!decoded.is_empty()).then_some(Zeroizing::new(decoded))
}

/// Returns the timestamp step only when the exact OTP for the current step matches.
/// The caller must persist and enforce the last spent step atomically.
pub fn verify(secret: &str, otp: &str, now_ms: u64) -> Option<u64> {
    if otp.len() != 6 || !otp.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let data = decoded(secret)?;
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&data).ok()?;
    let step = now_ms / PERIOD_MS;
    mac.update(&step.to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = (tag[tag.len() - 1] & 0xf) as usize;
    let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().ok()?) & 0x7fff_ffff;
    let code = format!("{:06}", value % 1_000_000);
    super::hash_equals(code.as_bytes(), otp.as_bytes()).then_some(step)
}
