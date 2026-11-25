//! Public-key verification shared by OIDC ID tokens and WebAuthn assertions.
//!
//! Keys are the coordinates of a JSON Web Key (`n`/`e` for RSA, `x`/`y` for
//! P-256). The constructors validate the material before it reaches Web Crypto,
//! so a provider or authenticator that sends a malformed key is refused with a
//! verification failure rather than an exception from `importKey`.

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
        // A P-256 coordinate is 32 bytes and the point at infinity is not a
        // valid credential key. Web Crypto rejects the rest of the curve checks.
        (x.len() == 32 && y.len() == 32 && x.iter().chain(y).any(|byte| *byte != 0)).then_some(Self::Es256(x, y))
    }

    pub(crate) fn rs256(n: &'a [u8], e: &'a [u8]) -> Option<Self> {
        ((256..=512).contains(&n.len())
            && n[0] >= 128
            // An RSA modulus is odd; an even one cannot be a product of primes.
            && n.last()? & 1 != 0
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

/// `crypto.subtle`, when the runtime exposes one. A runtime without Web Crypto
/// (or with a non-object `subtle` property) fails verification instead of
/// wrapping an unusable handle and throwing from a Web Crypto call.
pub(crate) fn subtle() -> Option<web_sys::SubtleCrypto> {
    let crypto = Reflect::get(&global(), &JsValue::from_str("crypto")).ok()?;
    if !crypto.is_object() {
        return None;
    }
    let subtle = Reflect::get(&crypto, &JsValue::from_str("subtle")).ok()?;
    if !subtle.is_object() {
        return None;
    }
    Some(subtle.unchecked_into())
}
