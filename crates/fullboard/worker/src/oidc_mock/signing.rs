//! RSA signing for the local OIDC mock.
//!
//! The private key is a JSON Web Key supplied through the
//! `_APP_MOCK_OIDC_PRIVATE_JWK` secret. It never lives in the repository and
//! every route that reads it is gated on a loopback request plus
//! `_APP_ENV=development`.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use worker::{
    Env, Error, Request, Result,
    js_sys::{Array, JSON, Object, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::public_keys::{PublicKey, subtle};

pub(crate) fn private_key(request: &Request, env: &Env) -> Result<Option<String>> {
    let url = request.url()?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let development = env.var("_APP_ENV").is_ok_and(|value| value.to_string() == "development");
    Ok(if local && development {
        env.secret("_APP_MOCK_OIDC_PRIVATE_JWK").ok().map(|key| key.to_string())
    } else {
        None
    })
}

pub(crate) fn verification_key(request: &Request, env: &Env) -> Result<Option<Value>> {
    private_key(request, env)?.as_deref().map(public_key).transpose()
}

pub(crate) fn public_key(private: &str) -> Result<Value> {
    let key: Value = serde_json::from_str(private).map_err(|_| invalid_key())?;
    let n = key["n"].as_str().ok_or_else(invalid_key)?;
    let e = key["e"].as_str().ok_or_else(invalid_key)?;
    let n_bytes = URL_SAFE_NO_PAD.decode(n).map_err(|_| invalid_key())?;
    let e_bytes = URL_SAFE_NO_PAD.decode(e).map_err(|_| invalid_key())?;
    if key["kty"] != "RSA" || !key["d"].is_string() || PublicKey::rs256(&n_bytes, &e_bytes).is_none() {
        return Err(invalid_key());
    }
    let fingerprint = format!("{:x}", Sha1::digest(n_bytes));
    Ok(json!({"kty":"RSA","use":"sig","alg":"RS256","kid":&fingerprint[..16],"n":n,"e":e}))
}

/// Signs an arbitrary claim set with the local key. The caller supplies the
/// base header (`alg`, `kid`, `typ`) through [`sign_jwt`]; this is the single
/// signing path used by both the legacy `id-token` route and the OIDC token
/// endpoint.
pub(crate) async fn sign_jwt(private: &str, extras: Map<String, Value>, claims: &Value) -> Option<String> {
    let key = public_key(private).ok()?;
    let mut header = Map::from_iter([
        ("alg".to_owned(), json!("RS256")),
        ("kid".to_owned(), key["kid"].clone()),
        ("typ".to_owned(), json!("JWT")),
    ]);
    header.extend(extras);
    let message = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).ok()?),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).ok()?)
    );
    let signature = sign(private, message.as_bytes()).await?;
    Some(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

async fn sign(private: &str, message: &[u8]) -> Option<Vec<u8>> {
    let subtle = subtle()?;
    let jwk: Object = JSON::parse(private).ok()?.dyn_into().ok()?;
    let algorithm: Object = JSON::parse(r#"{"name":"RSASSA-PKCS1-v1_5","hash":"SHA-256"}"#).ok()?.dyn_into().ok()?;
    let usages = Array::of1(&JsValue::from_str("sign"));
    let key = subtle.import_key_with_object("jwk", &jwk, &algorithm, false, &usages).ok()?;
    let key: web_sys::CryptoKey = JsFuture::from(key).await.ok()?.unchecked_into();
    let signature = subtle.sign_with_str_and_js_u8_array("RSASSA-PKCS1-v1_5", &key, &Uint8Array::from(message)).ok()?;
    Some(Uint8Array::new(&JsFuture::from(signature).await.ok()?).to_vec())
}

pub(crate) fn invalid_key() -> Error {
    Error::RustError("invalid local synthetic OIDC signing key".into())
}
