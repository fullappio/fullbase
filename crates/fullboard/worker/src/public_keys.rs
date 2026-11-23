use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use worker::{
    js_sys::{Array, JSON, Object, Reflect, Uint8Array, global},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

pub(crate) enum PublicKey<'a> {
    Es256(&'a [u8], &'a [u8]),
    Rs256(&'a [u8], &'a [u8]),
}

impl<'a> PublicKey<'a> {
    pub(crate) fn es256(x: &'a [u8], y: &'a [u8]) -> Option<Self> {
        (x.len() == 32 && y.len() == 32).then_some(Self::Es256(x, y))
    }

    pub(crate) fn rs256(n: &'a [u8], e: &'a [u8]) -> Option<Self> {
        ((256..=512).contains(&n.len())
            && n[0] >= 128
            && (1..=4).contains(&e.len())
            && e[0] != 0
            && e.last()? & 1 != 0
            && (e.len() > 1 || e[0] >= 3))
            .then_some(Self::Rs256(n, e))
    }

    pub(crate) async fn is_usable(&self) -> bool {
        self.import().await.is_some()
    }

    async fn import(&self) -> Option<(web_sys::SubtleCrypto, web_sys::CryptoKey)> {
        let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
        let (algorithm, jwk) = match self {
            Self::Es256(x, y) => (
                json!({"name":"ECDSA","namedCurve":"P-256"}),
                json!({"kty":"EC","crv":"P-256","x":encode(x),"y":encode(y),"ext":false}),
            ),
            Self::Rs256(n, e) => (
                json!({"name":"RSASSA-PKCS1-v1_5","hash":"SHA-256"}),
                json!({"kty":"RSA","n":encode(n),"e":encode(e),"ext":false}),
            ),
        };
        let subtle = subtle()?;
        let algorithm: Object = JSON::parse(&algorithm.to_string()).ok()?.dyn_into().ok()?;
        let jwk: Object = JSON::parse(&jwk.to_string()).ok()?.dyn_into().ok()?;
        let usages = Array::of1(&JsValue::from_str("verify"));
        let promise = subtle.import_key_with_object("jwk", &jwk, &algorithm, false, &usages).ok()?;
        let key = JsFuture::from(promise).await.ok()?.unchecked_into();
        Some((subtle, key))
    }

    pub(crate) async fn verify(&self, raw: &[u8], message: &[u8]) -> bool {
        let algorithm = match self {
            Self::Es256(..) if raw.len() == 64 => json!({"name":"ECDSA","hash":"SHA-256"}),
            Self::Rs256(n, _) if n.len() == raw.len() => json!({"name":"RSASSA-PKCS1-v1_5"}),
            _ => return false,
        };
        let Some((subtle, key)) = self.import().await else { return false };
        let Ok(algorithm) = JSON::parse(&algorithm.to_string()).and_then(|value| value.dyn_into::<Object>()) else {
            return false;
        };
        let Ok(promise) = subtle.verify_with_object_and_js_u8_array_and_js_u8_array(
            &algorithm,
            &key,
            &Uint8Array::from(raw),
            &Uint8Array::from(message),
        ) else {
            return false;
        };
        JsFuture::from(promise).await.ok().and_then(|value| value.as_bool()) == Some(true)
    }
}

pub(crate) fn subtle() -> Option<web_sys::SubtleCrypto> {
    let crypto = Reflect::get(&global(), &JsValue::from_str("crypto")).ok()?;
    if !crypto.is_object() {
        return None;
    }
    let crypto: web_sys::Crypto = crypto.unchecked_into();
    Some(crypto.subtle())
}
