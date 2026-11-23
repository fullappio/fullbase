use std::{collections::BTreeMap, sync::LazyLock};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::{
    AbortSignal, Date, Env, Fetch, Method, Request, RequestInit, RequestRedirect, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{account::oauth2::transport::Transport, http, identifiers, oidc_mock, public_keys::PublicKey};

const SKEW: f64 = 60.0;
const MAX_AGE: f64 = 86_400.0;
const JWKS_TTL_MS: f64 = 21_600_000.0;
const REFRESH_INTERVAL_MS: f64 = 60_000.0;
const MAX_JWKS_BYTES: usize = 65_536;
const FETCH_FAILED: &str = "Failed to fetch the provider signing keys. Please try again.";
const INVALID_DOCUMENT: &str = "The provider returned an invalid signing key document. Please try again.";

static PROFILES: LazyLock<BTreeMap<String, Profile>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/native-oidc-providers.json")))
        .expect("invalid native OIDC profile catalogue")
});

#[derive(Deserialize, Clone)]
pub(super) struct Profile {
    issuers: Vec<String>,
    jwks_url: String,
    nonce_required: bool,
    mock: bool,
}

#[derive(Deserialize)]
struct Header {
    kid: Option<String>,
    alg: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Jwk {
    kid: String,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct Cached {
    keys: String,
    expires_at_ms: f64,
}

pub(super) enum Rejection {
    Invalid(&'static str),
    Provider(&'static str),
}

impl Rejection {
    pub(super) fn response(self) -> Result<Response> {
        match self {
            Self::Invalid(message) => http::error(401, "user_oauth2_token_invalid", message),
            Self::Provider(message) => http::error(424, "user_oauth2_provider_error", message),
        }
    }
}

pub(super) struct Verified {
    pub claims: Value,
    pub valid_until_ms: f64,
}

pub(super) fn profile(request: &Request, env: &Env, id: &str) -> Result<Option<&'static Profile>> {
    let Some(profile) = PROFILES.get(id) else { return Ok(None) };
    if profile.mock && oidc_mock::verification_key(request, env)?.is_none() {
        return Ok(None);
    }
    Ok(Some(profile))
}

pub(super) fn provider_choices(request: &Request, env: &Env) -> Result<String> {
    let mock = oidc_mock::verification_key(request, env)?.is_some();
    Ok(PROFILES
        .iter()
        .filter(|(_, profile)| !profile.mock || mock)
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>()
        .join(", "))
}

pub(super) async fn verify_apple_code(
    request: &Request,
    env: &Env,
    db: &D1Database,
    encoded: &str,
    client_id: &str,
) -> Result<Option<Verified>> {
    // The nonce for this grant was checked on the browser flow before the code exchange.
    let mut profile = PROFILES.get("apple").expect("Apple OIDC profile").clone();
    profile.nonce_required = false;
    Ok(verify(request, env, db, &profile, encoded, &[client_id], "").await?.ok())
}

pub(super) async fn verify(
    request: &Request,
    env: &Env,
    db: &D1Database,
    profile: &Profile,
    encoded: &str,
    audiences: &[&str],
    nonce: &str,
) -> Result<std::result::Result<Verified, Rejection>> {
    let reject = |message| Ok(Err(Rejection::Invalid(message)));
    let chunks: Vec<_> = encoded.splitn(4, '.').collect();
    let [head, payload, signature] = chunks.as_slice() else { return reject("Malformed token") };
    let Some(header) = decode::<Header>(head) else { return reject("Malformed token") };
    let Some(kid) = header.kid.as_deref().filter(|kid| !kid.is_empty() && kid.len() <= 256) else {
        return reject("Missing key ID");
    };
    let signing_key = if profile.mock {
        oidc_mock::verification_key(request, env)?
            .filter(|key| key["kid"] == kid)
            .and_then(|key| serde_json::from_value(key).ok())
    } else {
        let target = Transport::for_request(request, env)?.target(&Url::parse(&profile.jwks_url)?);
        match key_for(db, target.as_str(), kid).await? {
            Ok(key) => key,
            Err(reason) => return Ok(Err(reason)),
        }
    };
    let Some(key) = signing_key else { return reject("Unknown signing key") };
    let Some((n, e)) = key.parameters() else { return reject("Invalid signing key") };
    let Some(key) = PublicKey::rs256(&n, &e) else { return reject("Invalid signing key") };
    // The header is checked for compatibility, but never selects the verification algorithm.
    match header.alg.as_deref() {
        None | Some("" | "0") => return reject("Invalid token: Missing header algo"),
        Some("HS256" | "HS384" | "HS512" | "RS256" | "RS384" | "RS512") => (),
        Some(_) => return reject("Invalid token: Unsupported header algo"),
    }
    let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
        return reject("Invalid token: Signature failed");
    };
    if !key.verify(&signature, &encoded.as_bytes()[..head.len() + payload.len() + 1]).await {
        return reject("Invalid token: Signature failed");
    }

    let Some(claims) = decode::<Value>(payload) else { return reject("JSON failed: Syntax error") };
    let now = (Date::now().as_millis() / 1000) as f64;
    let expiry = timestamp(&claims["exp"]);
    let issued = timestamp(&claims["iat"]);
    if expiry.is_some_and(|time| now >= time + SKEW) || issued.is_some_and(|time| now >= time + MAX_AGE - SKEW) {
        return reject("Invalid token: Expired");
    }
    if timestamp(&claims["nbf"]).is_some_and(|time| now <= time - SKEW) {
        return reject("Invalid token: Not now");
    }
    let Some(expiry) = expiry else { return reject("Token expired") };
    if issued.is_some_and(|time| time > now + SKEW) {
        return reject("Token issued in the future");
    }
    if !profile.issuers.iter().any(|issuer| claims["iss"].as_str() == Some(issuer)) {
        return reject("Invalid issuer");
    }
    let allowed = |value: &Value| value.as_str().is_some_and(|audience| audiences.contains(&audience));
    if !allowed(&claims["aud"]) && !claims["aud"].as_array().is_some_and(|list| list.iter().any(allowed)) {
        return reject("Audience mismatch. Add the token's client ID to the provider configuration.");
    }
    let token_nonce = claims["nonce"].as_str().filter(|nonce| !nonce.is_empty());
    if (profile.nonce_required && token_nonce.is_none()) || (token_nonce.is_some() && nonce.is_empty()) {
        return reject("Nonce required");
    }
    if let Some(token_nonce) = token_nonce {
        let hashed_nonce = format!("{:x}", Sha256::digest(nonce.as_bytes()));
        if !utopia_auth::hash_equals(token_nonce.as_bytes(), nonce.as_bytes())
            && !utopia_auth::hash_equals(token_nonce.as_bytes(), hashed_nonce.as_bytes())
        {
            return reject("Nonce mismatch");
        }
    }
    if claims["sub"].as_str().is_none_or(|subject| subject.is_empty() || subject.chars().count() > 2048) {
        return reject("Missing subject");
    }
    let end = issued.map_or(expiry + SKEW, |time| (expiry + SKEW).min(time + MAX_AGE - SKEW));
    // Keep the integer Unix-second comparison when rechecking the proof inside D1.
    let valid_until_ms = end.ceil().min(253_402_300_800.0) * 1000.0;
    Ok(Ok(Verified { claims, valid_until_ms }))
}

fn decode<T: serde::de::DeserializeOwned>(encoded: &str) -> Option<T> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).ok()?).ok()
}

fn timestamp(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|time| time.is_finite())
}

impl Jwk {
    fn parameters(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        Some((URL_SAFE_NO_PAD.decode(&self.n).ok()?, URL_SAFE_NO_PAD.decode(&self.e).ok()?))
    }

    fn supported(&self) -> bool {
        !self.kid.is_empty()
            && self.kid.len() <= 256
            && self.parameters().is_some_and(|(n, e)| PublicKey::rs256(&n, &e).is_some())
    }
}

async fn key_for(db: &D1Database, url: &str, kid: &str) -> Result<std::result::Result<Option<Jwk>, Rejection>> {
    let read =
        || db.prepare("SELECT keys,expires_at_ms FROM platform_oidc_jwks WHERE url=?1").bind_refs([&D1Type::Text(url)]);
    if let Some(cached) = read()?.first::<Cached>(None).await?
        && cached.expires_at_ms > Date::now().as_millis() as f64
        && let Some(key) = find_key(&cached.keys, kid)?
    {
        return Ok(Ok(Some(key)));
    }

    // Serialize refreshes across isolates and throttle misses even when the network fails.
    let nonce = identifiers::mutation_token()?;
    let now = Date::now().as_millis() as f64;
    let lease = db
        .prepare(
            "INSERT INTO platform_oidc_jwks(url, refresh_after_ms, lease) VALUES (?1,?2,?3)
         ON CONFLICT(url) DO UPDATE SET refresh_after_ms=excluded.refresh_after_ms,lease=excluded.lease
         WHERE platform_oidc_jwks.refresh_after_ms<=?4 RETURNING lease",
        )
        .bind_refs([
            &D1Type::Text(url),
            &D1Type::Real(now + REFRESH_INTERVAL_MS),
            &D1Type::Text(&nonce),
            &D1Type::Real(now),
        ])?
        .first::<String>(Some("lease"))
        .await?;
    if lease.is_none() {
        return Ok(match read()?.first::<Cached>(None).await? {
            Some(cached) if cached.expires_at_ms > now => Ok(find_key(&cached.keys, kid)?),
            _ => Err(Rejection::Provider(FETCH_FAILED)),
        });
    }
    let keys = match fetch_keys(url).await {
        Ok(keys) => keys,
        Err(err) => return Ok(Err(err)),
    };
    let serialized = serde_json::to_string(&keys)?;
    db.prepare("UPDATE platform_oidc_jwks SET keys=?3,expires_at_ms=?4 WHERE url=?1 AND lease=?2")
        .bind_refs([
            &D1Type::Text(url),
            &D1Type::Text(&nonce),
            &D1Type::Text(&serialized),
            &D1Type::Real(Date::now().as_millis() as f64 + JWKS_TTL_MS),
        ])?
        .run()
        .await?;
    Ok(Ok(keys.into_iter().find(|key| key.kid == kid)))
}

fn find_key(keys: &str, kid: &str) -> Result<Option<Jwk>> {
    Ok(serde_json::from_str::<Vec<Jwk>>(keys)?.into_iter().find(|key| key.kid == kid))
}

async fn fetch_keys(url: &str) -> std::result::Result<Vec<Jwk>, Rejection> {
    let unavailable = |_| Rejection::Provider(FETCH_FAILED);
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_redirect(RequestRedirect::Error);
    let request = Request::new_with_init(url, &init).map_err(unavailable)?;
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(10_000).into();
    let mut response = Fetch::Request(request).send_with_signal(&signal).await.map_err(unavailable)?;
    if response.status_code() != 200 {
        return Err(Rejection::Provider(FETCH_FAILED));
    }
    let mut stream = response.stream().map_err(unavailable)?;
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(unavailable)?;
        if chunk.len() > MAX_JWKS_BYTES - data.len() {
            return Err(Rejection::Provider(INVALID_DOCUMENT));
        }
        data.extend(chunk);
    }
    let document: Value = serde_json::from_slice(&data).map_err(|_| Rejection::Provider(INVALID_DOCUMENT))?;
    let keys = document["keys"].as_array().ok_or(Rejection::Provider(INVALID_DOCUMENT))?;
    let mut valid = BTreeMap::new();
    for key in keys.iter().filter(|key| {
        key["kty"] == "RSA"
            && (key["use"].is_null() || key["use"] == "sig")
            && (key["alg"].is_null() || key["alg"] == "RS256")
    }) {
        if let Ok(key) = serde_json::from_value::<Jwk>(key.clone())
            && key.supported()
        {
            valid.insert(key.kid.clone(), key);
        }
    }
    Ok(valid.into_values().collect())
}
