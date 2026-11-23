use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use worker::{
    Date,
    js_sys::{Array, JSON, Object, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::public_keys::subtle;

pub(in crate::account) async fn client_secret(client_id: &str, settings: &Value) -> Option<String> {
    let pem = settings["p8"].as_str()?;
    let key = settings["keyID"].as_str()?.trim();
    let team = settings["teamID"].as_str()?.trim();
    if [client_id, key, team].iter().any(|value| value.is_empty()) {
        return None;
    }
    let data = pem.trim().strip_prefix("-----BEGIN PRIVATE KEY-----")?.strip_suffix("-----END PRIVATE KEY-----")?;
    let data: String = data.chars().filter(|character| !character.is_ascii_whitespace()).collect();
    let der = STANDARD.decode(data).ok()?;
    let now = Date::now().as_millis() / 1000;
    let claims = json!({"iss":team,"iat":now,"exp":now+180*86_400,"aud":"https://appleid.apple.com","sub":client_id});
    let header = json!({"alg":"ES256","kid":key});
    let message =
        format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let subtle = subtle()?;
    let algorithm: Object = JSON::parse(r#"{"name":"ECDSA","namedCurve":"P-256"}"#).ok()?.dyn_into().ok()?;
    let pkcs8: Object = Uint8Array::from(der.as_slice()).unchecked_into();
    let usages = Array::of1(&JsValue::from_str("sign"));
    let key = subtle.import_key_with_object("pkcs8", &pkcs8, &algorithm, false, &usages).ok()?;
    let key: web_sys::CryptoKey = JsFuture::from(key).await.ok()?.unchecked_into();
    let signature_algorithm: Object = JSON::parse(r#"{"name":"ECDSA","hash":"SHA-256"}"#).ok()?.dyn_into().ok()?;
    let signature = subtle
        .sign_with_object_and_js_u8_array(&signature_algorithm, &key, &Uint8Array::from(message.as_bytes()))
        .ok()?;
    let signature = Uint8Array::new(&JsFuture::from(signature).await.ok()?).to_vec();
    (signature.len() == 64).then(|| format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
}
