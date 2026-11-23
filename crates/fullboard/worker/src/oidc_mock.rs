use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use worker::{
    Env, Error, Method, Request, Response, Result,
    js_sys::{Array, JSON, Object, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::{
    http,
    public_keys::{PublicKey, subtle},
};

pub(crate) enum Route {
    IdToken,
    Jwks,
    Native,
}

impl Route {
    pub(crate) fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/mock/tests/general/oauth2/id-token") => Some(Self::IdToken),
            (Method::Get, "/v1/mock/tests/general/oauth2/jwks") => Some(Self::Jwks),
            (Method::Patch, "/v1/mock/tests/general/oauth2/native") => Some(Self::Native),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let Some(private) = private_key(request, env)? else {
            return http::route_not_found();
        };
        if matches!(self, Self::Native) {
            return crate::project::configure_mock_native(request, env).await;
        }
        let key = public_key(&private)?;
        let payload = match self {
            Self::Native => unreachable!("mock configuration is handled before signing"),
            Self::Jwks => json!({"keys":[key]}),
            Self::IdToken => {
                let url = request.url()?;
                let get =
                    |name| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned());
                let Some(claims) = get("claims") else {
                    return http::error(400, "general_argument_invalid", "Param \"claims\" is not optional.");
                };
                let header = get("header").unwrap_or_default();
                if claims.chars().count() > 4096 || header.chars().count() > 1024 {
                    return http::error(400, "general_mock", "Invalid claims or header");
                }
                let claims = match serde_json::from_str::<Value>(&claims) {
                    Ok(claims @ (Value::Object(_) | Value::Array(_))) => claims,
                    _ => return http::error(400, "general_mock", "Invalid claims or header"),
                };
                let extras = match header.as_str() {
                    "" => Map::new(),
                    _ => match serde_json::from_str::<Map<String, Value>>(&header) {
                        Ok(extras) => extras,
                        Err(_) => return http::error(400, "general_mock", "Invalid claims or header"),
                    },
                };
                let mut header = Map::from_iter([
                    ("alg".to_owned(), json!("RS256")),
                    ("kid".to_owned(), key["kid"].clone()),
                    ("typ".to_owned(), json!("JWT")),
                ]);
                header.extend(extras);
                let message = format!(
                    "{}.{}",
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
                );
                let signature = sign(&private, message.as_bytes()).await.ok_or_else(invalid_key)?;
                json!({"token":format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature))})
            }
        };
        let mut response = http::json_response(&payload)?;
        response.headers_mut().set("Cache-Control", "private, no-store")?;
        Ok(response)
    }
}

fn private_key(request: &Request, env: &Env) -> Result<Option<String>> {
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

fn public_key(private: &str) -> Result<Value> {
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

fn invalid_key() -> Error {
    Error::RustError("invalid local synthetic OIDC signing key".into())
}
