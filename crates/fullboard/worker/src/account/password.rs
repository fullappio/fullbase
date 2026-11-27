use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version, password_hash::SaltString,
};
use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use md5::Md5;
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use utopia_auth::{firebase, hash_equals, phpass, scrypt};
use worker::{Env, Error, Response, Result};

use super::policy::{self, Policy};
use crate::http;

const MEMORY_COST: u32 = 7168;
const TIME_COST: u32 = 5;
const THREADS: u32 = 1;
// Argon2 imports accept up to 256 MiB of memory (see users/create.rs). Keep the
// verification cap aligned with that import maximum, but bounded: anything above
// the import limit is refused instead of letting one request pin the isolate.
const MAX_VERIFY_MEMORY: i64 = 256 * 1024 * 1024;
const MAX_SCRYPT_MEMORY: i64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct State {
    pub password_hash: Option<String>,
    pub password_history: String,
    pub password_algorithm: String,
    pub password_options: String,
    pub password_changed_at_ms: Option<i64>,
}

pub(super) struct Replacement {
    pub hash: String,
    pub history: String,
    pub breach: Value,
}

impl State {
    pub fn replacement(
        &self,
        env: &Env,
        policy: &Policy,
        user: &str,
        profile: &Value,
        value: &str,
    ) -> Result<std::result::Result<Replacement, Response>> {
        let field = |key| profile.get(key).and_then(Value::as_str).unwrap_or_default();
        if policy.personal_password_for_account(value, user, field("email"), field("name"), field("phone"), true) {
            return Ok(Err(super::users::personal_password_error()?));
        }
        let mut history: Vec<String> = serde_json::from_str(&self.password_history)?;
        let limit = policy.password_history.unwrap_or(0) as usize;
        if limit != 0 {
            let options: Value = serde_json::from_str(&self.password_options)?;
            if history.iter().any(|saved| {
                let algorithm = if saved.starts_with("$argon2") { "argon2" } else { &self.password_algorithm };
                check(value, algorithm, saved, &options).is_some()
            }) {
                return Ok(Err(http::error(
                    400,
                    "user_password_recently_used",
                    "The password you are trying to use is similar to your previous password. For your security, please choose a different password and try again.",
                )?));
            }
        }
        let breach = match policy::read_breach(policy, env, value)? {
            Ok(breach) => breach,
            Err(response) => return Ok(Err(response)),
        };
        if policy.reject_pwned_users(breach) {
            return Ok(Err(policy::pwned_error()?));
        }
        let new = hash(value)?;
        if limit != 0 {
            history.push(new.clone());
            history.drain(..history.len().saturating_sub(limit));
        }
        Ok(Ok(Replacement { hash: new, history: serde_json::to_string(&history)?, breach: json!(breach) }))
    }
}

/// `$proofForPassword->getHash()->getOptions()` of the reference
/// (`app/init/resources/request.php:108-113`): the `Argon2` constructor stores
/// `type` first, then the three setters overwrite the costs
/// (`crates/extension/src/auth/hashes.rs:200-203`).
pub(crate) fn current_options() -> &'static str {
    r#"{"type":"argon2","memory_cost":7168,"time_cost":5,"threads":1}"#
}

fn current_hasher() -> Argon2<'static> {
    let params = Params::new(MEMORY_COST, TIME_COST, THREADS, Some(32)).expect("valid Appwrite Argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub(super) fn hash(password: &str) -> Result<String> {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt).map_err(|error| Error::RustError(error.to_string()))?;
    let salt = SaltString::encode_b64(&salt).map_err(|error| Error::RustError(error.to_string()))?;
    current_hasher()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| Error::RustError(error.to_string()))
}

pub(super) fn check(password: &str, algorithm: &str, saved: &str, options: &Value) -> Option<bool> {
    let bytes = password.as_bytes();
    let is_current = match algorithm {
        "argon2" => {
            let hash = PasswordHash::new(saved).ok()?;
            if !matches!(hash.algorithm.as_str(), "argon2id" | "argon2i") {
                return None;
            }
            let params = Params::try_from(&hash).ok()?;
            if i64::from(params.m_cost()) * 1024 > MAX_VERIFY_MEMORY || params.t_cost() > 10 || params.p_cost() > 8 {
                return None;
            }
            current_hasher().verify_password(bytes, &hash).ok()?;
            hash.algorithm == Algorithm::Argon2id.ident()
                && hash.version == Some(u32::from(Version::V0x13))
                && params.m_cost() == MEMORY_COST
                && params.t_cost() == TIME_COST
                && params.p_cost() == THREADS
        }
        "bcrypt" => {
            verify_bcrypt(bytes, saved)?;
            false
        }
        "md5" => {
            matches_hex::<Md5>(bytes, saved)?;
            false
        }
        "sha" => {
            verify_sha(bytes, saved, options.get("version").and_then(Value::as_str).unwrap_or("sha256"))?;
            false
        }
        "scrypt" => {
            let cost = |key, default| options.get(key).and_then(Value::as_i64).unwrap_or(default);
            let (cpu, memory, parallel, length) =
                (cost("costCpu", 8), cost("costMemory", 14), cost("costParallel", 1), cost("length", 64));
            if cpu > 65_536
                || memory > 16
                || parallel > 4
                || length > 128
                || cpu.saturating_mul(memory).saturating_mul(128) > MAX_SCRYPT_MEMORY
            {
                return None;
            }
            let salt = options.get("salt")?.as_str()?.as_bytes();
            let key = scrypt::scrypt(bytes, salt, cpu, memory, parallel, length).ok()?;
            hash_equals(saved.as_bytes(), hex(&key).as_bytes()).then_some(())?;
            false
        }
        "scryptMod" => {
            let option = |key| STANDARD_PAD_INDIFFERENT.decode(options.get(key)?.as_str()?).ok();
            let salted =
                firebase::hash(bytes, &option("salt")?, &option("saltSeparator")?, &option("signerKey")?).ok()?;
            let expected = STANDARD_PAD_INDIFFERENT.decode(saved).ok()?;
            hash_equals(&expected, &salted).then_some(())?;
            false
        }
        "phpass" => {
            verify_phpass(bytes, saved)?;
            false
        }
        _ => return None,
    };
    Some(is_current)
}

fn verify_bcrypt(bytes: &[u8], hash: &str) -> Option<()> {
    let cost: u32 = hash.split('$').nth(2)?.parse().ok()?;
    // Deliberate port cap: PHP's crypt() accepts costs 4..=31, but the Worker
    // refuses anything above 16 so a stored hash cannot pin a request for minutes.
    if !(4..=16).contains(&cost) || bytes.contains(&0) {
        return None;
    }
    bcrypt::verify(bytes, hash).ok()?.then_some(())
}

fn verify_phpass(bytes: &[u8], hash: &str) -> Option<()> {
    let saved = hash.as_bytes();
    if !saved.starts_with(b"$P$") && !saved.starts_with(b"$H$") {
        return verify_bcrypt(bytes, hash);
    }
    phpass::verify(bytes, saved)?.then_some(())
}

fn verify_sha(bytes: &[u8], hash: &str, version: &str) -> Option<()> {
    match version {
        "sha1" => matches_hex::<Sha1>(bytes, hash),
        "sha224" => matches_hex::<Sha224>(bytes, hash),
        "sha256" => matches_hex::<Sha256>(bytes, hash),
        "sha384" => matches_hex::<Sha384>(bytes, hash),
        "sha512/224" => matches_hex::<Sha512_224>(bytes, hash),
        "sha512/256" => matches_hex::<Sha512_256>(bytes, hash),
        "sha512" => matches_hex::<Sha512>(bytes, hash),
        "sha3-224" => matches_hex::<Sha3_224>(bytes, hash),
        "sha3-256" => matches_hex::<Sha3_256>(bytes, hash),
        "sha3-384" => matches_hex::<Sha3_384>(bytes, hash),
        "sha3-512" => matches_hex::<Sha3_512>(bytes, hash),
        _ => None,
    }
}

fn matches_hex<Hash: Digest>(bytes: &[u8], hash: &str) -> Option<()> {
    let computed = hex(&Hash::digest(bytes));
    hash_equals(hash.as_bytes(), computed.as_bytes()).then_some(())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut output, "{byte:02x}").expect("String writes cannot fail");
    }
    output
}
