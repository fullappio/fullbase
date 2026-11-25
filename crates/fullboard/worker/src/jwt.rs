//! Platform JWTs: HS256 tokens signed with `_APP_OPENSSL_KEY_V{n}`.
//!
//! The reference mints every platform token through `Ahc\Jwt\JWT` with the
//! current instance key: `alg` is pinned to HS256, `typ` is JWT, and a token
//! never carries a `kid` (`EncryptionKey::decode` registers no key set, so the
//! dependency rejects one as an unknown key ID). Expiring, project and session
//! claims are checked by the consumers (`access::jwt_claims`,
//! `session::resolve_jwt`); this module owns only the signature mechanics.
//!
//! Rotation follows the reference `EncryptionKey` rules: new tokens are signed
//! with `_APP_OPENSSL_KEY_CURRENT`, and every key from
//! `_APP_OPENSSL_KEY_OLDEST` up to the first missing version is accepted. The
//! shipped placeholder `your-secret-key` is never accepted as a signing key.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2_11::Sha256;
use worker::{Env, Error, Result};

type Signer = Hmac<Sha256>;

/// The exact header `Ahc\Jwt\JWT` writes for `encode()`: `typ` first, then the
/// algorithm. Keeping the byte string literal keeps minted tokens identical to
/// the reference for the same claims and timestamp.
const HEADER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9";
const PLACEHOLDER: &str = "your-secret-key";

pub(crate) struct Keys(Vec<String>);

impl Keys {
    /// The key new tokens are signed with.
    pub fn current(env: &Env) -> Result<Self> {
        let version = version(env, "_APP_OPENSSL_KEY_CURRENT");
        let key = key(env, version)
            .filter(|key| key != PLACEHOLDER)
            .ok_or_else(|| Error::RustError("JWT signing key is unavailable".into()))?;
        Ok(Self(vec![key]))
    }

    /// Every key a token may still be signed with, current first. Versions are
    /// walked up from the oldest accepted one until one is not configured, so
    /// the next key can be deployed before it becomes current.
    pub fn accepted(env: &Env) -> Self {
        let current = version(env, "_APP_OPENSSL_KEY_CURRENT");
        let oldest = version(env, "_APP_OPENSSL_KEY_OLDEST");
        let mut values = key(env, current).into_iter().collect::<Vec<_>>();
        for version in oldest..=u32::MAX {
            if version == current {
                // The current key is already first; a deployment that has not
                // configured it yet can still verify with the older versions.
                continue;
            }
            let Some(secret) = key(env, version) else {
                break;
            };
            if secret != PLACEHOLDER && !values.contains(&secret) {
                values.push(secret);
            }
        }
        values.retain(|key| key != PLACEHOLDER);
        Self(values)
    }

    pub fn encode(&self, claims: &impl Serialize) -> Result<String> {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?);
        let message = format!("{HEADER}.{payload}");
        let mut mac = signer(&self.0[0]);
        mac.update(message.as_bytes());
        let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Ok(format!("{message}.{tag}"))
    }

    pub fn verify(&self, token: &str, max_len: usize) -> Option<Vec<u8>> {
        #[derive(Deserialize)]
        struct Header<'a> {
            alg: &'a str,
            kid: Option<&'a str>,
        }

        if token.len() > max_len {
            return None;
        }
        let (message, tag) = token.rsplit_once('.')?;
        let (header, payload) = message.split_once('.')?;
        let header = URL_SAFE_NO_PAD.decode(header).ok()?;
        let header: Header<'_> = serde_json::from_slice(&header).ok()?;
        // The algorithm is pinned, never selected from the header, so a token
        // cannot downgrade or switch families. `kid` is refused: the platform
        // has no key registry to resolve it against, matching the reference's
        // "Unknown key ID" failure instead of guessing a key.
        if header.alg != "HS256" || header.kid.is_some() {
            return None;
        }
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        if !self.0.iter().any(|key| {
            let mut mac = signer(key);
            mac.update(message.as_bytes());
            mac.verify_slice(&tag).is_ok()
        }) {
            return None;
        }
        URL_SAFE_NO_PAD.decode(payload).ok()
    }
}

fn signer(key: &str) -> Signer {
    Signer::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any size")
}

/// The configured key version. The reference reads it from the environment;
/// accept it as either a plain variable or a secret so the same deployment
/// layout as `_APP_OPENSSL_KEY_V{n}` works for both.
fn version(env: &Env, binding: &str) -> u32 {
    let value = env
        .var(binding)
        .ok()
        .map(|value| value.to_string())
        .or_else(|| env.secret(binding).ok().map(|value| value.to_string()));
    value.and_then(|value| value.parse().ok()).unwrap_or(1)
}

fn key(env: &Env, version: u32) -> Option<String> {
    let secret = env.secret(&format!("_APP_OPENSSL_KEY_V{version}")).ok()?.to_string();
    (!secret.is_empty()).then_some(secret)
}
