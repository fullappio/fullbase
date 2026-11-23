use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2_11::Sha256;
use worker::{Env, Response, Result};

use crate::{auth_secrets, http, session};

pub(super) fn model(id: &str, user: &str, stamp: &str, expire: &str, phrase: &str) -> Value {
    json!({"$id":id,"$createdAt":stamp,"userId":user,"secret":"","expire":expire,"phrase":phrase})
}

pub(super) fn key_version(env: &Env, name: &str) -> u32 {
    env.var(name).ok().and_then(|value| value.to_string().parse().ok()).unwrap_or(1)
}

pub(super) fn fingerprint(key: &str, version: u32, project: &str, user: &str, kind: &str, secret: &str) -> String {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any size");
    let purpose = if kind == "generic" { "account-token-proof" } else { "email-token-proof" };
    let context = utopia_auth::secrets::associated_data(project, user, purpose, kind);
    hmac.update(&context);
    hmac.update(secret.as_bytes());
    let proof = hmac.finalize().into_bytes();
    format!("v{version}:{}", base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, proof))
}

pub(super) fn fingerprints(env: &Env, project: &str, user: &str, kind: &str, secret: &str) -> Vec<String> {
    let mut proofs = vec![session::digest(secret)];
    let current = key_version(env, "_APP_OPENSSL_KEY_CURRENT");
    if let Ok(key) = auth_secrets::instance_key(env, current) {
        proofs.push(fingerprint(&key, current, project, user, kind, secret));
    }
    let oldest = key_version(env, "_APP_OPENSSL_KEY_OLDEST");
    for version in oldest..current {
        let Ok(key) = auth_secrets::instance_key(env, version) else { break };
        proofs.push(fingerprint(&key, version, project, user, kind, secret));
    }
    proofs
}

pub(super) fn invalid_token() -> Result<Response> {
    http::error(401, "user_invalid_token", "Invalid token passed in the request.")
}
