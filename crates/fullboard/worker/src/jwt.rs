use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2_11::Sha256;
use worker::{Env, Error, Result};

type Signer = Hmac<Sha256>;
const HEADER: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9";

pub(crate) struct Keys(Vec<String>);

impl Keys {
    pub fn current(env: &Env) -> Result<Self> {
        let version = version(env, "_APP_OPENSSL_KEY_CURRENT");
        let key = key(env, version)
            .filter(|key| key != "your-secret-key")
            .ok_or_else(|| Error::RustError("JWT signing key is unavailable".into()))?;
        Ok(Self(vec![key]))
    }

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
            if secret != "your-secret-key" && !values.contains(&secret) {
                values.push(secret);
            }
        }
        values.retain(|key| key != "your-secret-key");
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

fn version(env: &Env, binding: &str) -> u32 {
    env.var(binding).ok().and_then(|value| value.to_string().parse().ok()).unwrap_or(1)
}

fn key(env: &Env, version: u32) -> Option<String> {
    let secret = env.secret(&format!("_APP_OPENSSL_KEY_V{version}")).ok()?.to_string();
    (!secret.is_empty()).then_some(secret)
}
