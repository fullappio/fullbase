use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Url,
    js_sys::{Array, JSON, Object, Reflect, Uint8Array, global},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use super::cbor::{self, Value as Cbor};

pub(super) struct Party {
    pub id: String,
    pub name: String,
    pub origins: Vec<String>,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    method: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
    #[serde(rename = "topOrigin")]
    top_origin: Option<String>,
}

pub(super) fn encode(value: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(value)
}

pub(super) fn decode(value: &str) -> Option<Vec<u8>> {
    [URL_SAFE_NO_PAD, URL_SAFE, STANDARD, STANDARD_NO_PAD].into_iter().find_map(|engine| engine.decode(value).ok())
}

pub(super) fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

impl Party {
    pub fn fingerprint(&self) -> String {
        let mut origins = self.origins.clone();
        origins.sort_unstable();
        digest(format!("{}\n{}", self.id, origins.join("\n")).as_bytes())
    }

    fn permits(&self, origin: &str) -> bool {
        if self.origins.iter().any(|allowed| allowed == origin) {
            return true;
        }
        let Ok(url) = Url::parse(origin) else { return false };
        let Some(host) = url.host_str() else { return false };
        let Some((scheme, authority)) = origin.split_once("://") else { return false };
        if authority.contains(['/', '?', '#', '@', '\\']) || !matches!(scheme, "https" | "http") {
            return false;
        }
        if host == "localhost"
            && self.id == "localhost"
            && authority.starts_with("localhost:")
            && self.origins.iter().any(|allowed| allowed == &format!("{scheme}://localhost"))
        {
            return true;
        }
        authority == host
            && scheme == "https"
            && self.origins.iter().any(|allowed| {
                allowed.strip_prefix("https://*").is_some_and(|suffix| {
                    suffix.starts_with('.') && host.len() > suffix.len() && host.ends_with(suffix)
                })
            })
    }

    fn client_hash(&self, credential: &Value, method: &str, challenge: &str) -> Option<[u8; 32]> {
        let data = decode(credential["response"]["clientDataJSON"].as_str()?)?;
        let client: ClientData = serde_json::from_slice(&data).ok()?;
        if client.method != method
            || client.cross_origin
            || client.top_origin.is_some()
            || decode(&client.challenge)? != decode(challenge)?
            || !self.permits(&client.origin)
        {
            return None;
        }
        Some(Sha256::digest(data).into())
    }
}

pub(super) fn raw_id(credential: &Value) -> Option<Vec<u8>> {
    if credential["type"] != "public-key" || !credential["response"].is_object() {
        return None;
    }
    let raw = decode(credential["rawId"].as_str()?)?;
    let id = decode(credential["id"].as_str()?)?;
    (!raw.is_empty() && raw.len() <= 1023 && id == raw).then_some(raw)
}

pub(super) fn handle(record: &Value) -> Option<String> {
    let user = decode(record["userHandle"].as_str()?)?;
    (!user.is_empty() && user.len() <= 64).then(|| encode(user))
}

pub(super) fn descriptor(record: &Value) -> Option<Value> {
    let id = decode(record["publicKeyCredentialId"].as_str()?)?;
    let transports = record["transports"].as_array().cloned().unwrap_or_default();
    Some(json!({"id":encode(id),"type":"public-key","transports":transports}))
}

struct AuthData<'a> {
    flags: u8,
    counter: u32,
    tail: &'a [u8],
}

impl<'a> AuthData<'a> {
    fn parse(input: &'a [u8], rp: &str, attested: bool) -> Option<Self> {
        let mut tail = input;
        let checksum = cbor::take(&mut tail, 32)?;
        if checksum != Sha256::digest(rp.as_bytes()).as_slice() {
            return None;
        }
        let flags = cbor::take(&mut tail, 1)?[0];
        let counter = u32::from_be_bytes(cbor::take(&mut tail, 4)?.try_into().ok()?);
        if flags & 0x05 != 0x05 || (flags & 0x40 != 0) != attested || (flags & 0x10 != 0 && flags & 0x08 == 0) {
            return None;
        }
        Some(Self { flags, counter, tail })
    }

    fn extensions(&self, mut rest: &[u8]) -> Option<()> {
        if self.flags & 0x80 != 0 && !matches!(cbor::parse(&mut rest)?, Cbor::Map(_)) {
            return None;
        }
        rest.is_empty().then_some(())
    }

    fn backup_eligible(&self) -> bool {
        self.flags & 0x08 != 0
    }
    fn backed_up(&self) -> bool {
        self.flags & 0x10 != 0
    }
}

pub(super) async fn registration(
    party: &Party,
    challenge: &str,
    user_handle: &str,
    credential: &Value,
) -> Option<Value> {
    party.client_hash(credential, "webauthn.create", challenge)?;
    let id = raw_id(credential)?;
    let envelope = decode(credential["response"]["attestationObject"].as_str()?)?;
    let mut input = envelope.as_slice();
    let object = cbor::parse(&mut input)?;
    if !input.is_empty()
        || !matches!(object.field("fmt"), Some(Cbor::Text("none")))
        || !matches!(object.field("attStmt"), Some(Cbor::Map(items)) if items.is_empty())
    {
        return None;
    }
    let data = AuthData::parse(object.field("authData")?.bytes()?, &party.id, true)?;
    let mut tail = data.tail;
    let aaguid = cbor::take(&mut tail, 16)?;
    let length = u16::from_be_bytes(cbor::take(&mut tail, 2)?.try_into().ok()?);
    if cbor::take(&mut tail, usize::from(length))? != id {
        return None;
    }
    let start = tail;
    let public = cbor::parse(&mut tail)?;
    let key = Cose::parse(&public)?;
    if key.import().await.is_none() {
        return None;
    }
    data.extensions(tail)?;
    let transports = credential["response"]["transports"].as_array().cloned().unwrap_or_default();
    if transports.len() > 16 || transports.iter().any(|value| value.as_str().is_none_or(|text| text.len() > 32)) {
        return None;
    }
    let aaguid = aaguid.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let aaguid = [0..8, 8..12, 12..16, 16..20, 20..32].map(|range| &aaguid[range]).join("-");
    Some(json!({
        "publicKeyCredentialId":encode(id), "credentialPublicKey":encode(&start[..start.len()-tail.len()]),
        "userHandle":user_handle, "type":"public-key","transports":transports, "attestationType":"none",
        "aaguid":aaguid,"trustPath":[],"counter":data.counter,"backupEligible":data.backup_eligible(),
        "backupStatus":data.backed_up(),"uvInitialized":true,
    }))
}

pub(super) async fn authenticate(party: &Party, challenge: &str, credential: &Value, record: &Value) -> Option<Value> {
    let client_hash = party.client_hash(credential, "webauthn.get", challenge)?;
    if raw_id(credential)? != decode(record["publicKeyCredentialId"].as_str()?)? {
        return None;
    }
    let handle = decode(credential["response"]["userHandle"].as_str()?)?;
    if handle.is_empty() || handle != decode(record["userHandle"].as_str()?)? {
        return None;
    }
    let authenticator = decode(credential["response"]["authenticatorData"].as_str()?)?;
    let data = AuthData::parse(&authenticator, &party.id, false)?;
    data.extensions(data.tail)?;
    let eligible = record["backupEligible"].as_bool();
    if eligible.is_some_and(|eligible| eligible != data.backup_eligible()) {
        return None;
    }
    let last = u32::try_from(record["counter"].as_u64()?).ok()?;
    if eligible != Some(true) && data.counter <= last && (data.counter != 0 || last != 0) {
        return None;
    }
    let public = decode(record["credentialPublicKey"].as_str()?)?;
    let mut input = public.as_slice();
    let object = cbor::parse(&mut input)?;
    let key = Cose::parse(&object)?;
    if !input.is_empty() {
        return None;
    }
    let signature = decode(credential["response"]["signature"].as_str()?)?;
    let mut message = authenticator.clone();
    message.extend(client_hash);
    if !key.verify(&signature, &message).await {
        return None;
    }
    let mut record = record.clone();
    record["counter"] = json!(data.counter);
    record["backupEligible"] = json!(data.backup_eligible());
    record["backupStatus"] = json!(data.backed_up());
    record["uvInitialized"] = json!(true);
    Some(record)
}

enum Cose<'a> {
    Es256(&'a [u8], &'a [u8]),
    Rs256(&'a [u8], &'a [u8]),
}

impl<'a> Cose<'a> {
    fn parse(value: &Cbor<'a>) -> Option<Self> {
        match (value.get(1)?.integer()?, value.get(3)?.integer()?) {
            (2, -7) if value.get(-1)?.integer()? == 1 => {
                let x = value.get(-2)?.bytes()?;
                let y = value.get(-3)?.bytes()?;
                (x.len() == 32 && y.len() == 32).then_some(Self::Es256(x, y))
            }
            (3, -257) => {
                let n = value.get(-1)?.bytes()?;
                let e = value.get(-2)?.bytes()?;
                ((256..=512).contains(&n.len())
                    && n[0] >= 128
                    && (1..=4).contains(&e.len())
                    && e[0] != 0
                    && e.last()? & 1 != 0
                    && (e.len() > 1 || e[0] >= 3))
                    .then_some(Self::Rs256(n, e))
            }
            _ => None,
        }
    }

    async fn import(&self) -> Option<(web_sys::SubtleCrypto, web_sys::CryptoKey)> {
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
        let crypto = Reflect::get(&global(), &JsValue::from_str("crypto")).ok()?;
        if !crypto.is_object() {
            return None;
        }
        let crypto: web_sys::Crypto = crypto.unchecked_into();
        let subtle = crypto.subtle();
        let algorithm: Object = JSON::parse(&algorithm.to_string()).ok()?.dyn_into().ok()?;
        let jwk: Object = JSON::parse(&jwk.to_string()).ok()?.dyn_into().ok()?;
        let usages = Array::of1(&JsValue::from_str("verify"));
        let promise = subtle.import_key_with_object("jwk", &jwk, &algorithm, false, &usages).ok()?;
        let key = JsFuture::from(promise).await.ok()?.unchecked_into();
        Some((subtle, key))
    }

    async fn verify(&self, raw: &[u8], message: &[u8]) -> bool {
        let Some((subtle, key)) = self.import().await else { return false };
        let der;
        let (algorithm, signature) = match self {
            Self::Es256(..) => {
                let Some(decoded) = ecdsa(raw) else { return false };
                der = decoded;
                (json!({"name":"ECDSA","hash":"SHA-256"}), der.as_slice())
            }
            Self::Rs256(n, _) if n.len() == raw.len() => (json!({"name":"RSASSA-PKCS1-v1_5"}), raw),
            _ => return false,
        };
        let Ok(algorithm) = JSON::parse(&algorithm.to_string()).and_then(|value| value.dyn_into::<Object>()) else {
            return false;
        };
        let Ok(promise) = subtle.verify_with_object_and_js_u8_array_and_js_u8_array(
            &algorithm,
            &key,
            &Uint8Array::from(signature),
            &Uint8Array::from(message),
        ) else {
            return false;
        };
        JsFuture::from(promise).await.ok().and_then(|value| value.as_bool()) == Some(true)
    }
}

fn ecdsa(mut der: &[u8]) -> Option<[u8; 64]> {
    let header = cbor::take(&mut der, 2)?;
    if header[0] != 0x30 || usize::from(header[1]) != der.len() {
        return None;
    }
    let mut signature = [0; 64];
    for slot in signature.chunks_exact_mut(32) {
        let header = cbor::take(&mut der, 2)?;
        if header[0] != 2 || !(1..=33).contains(&header[1]) {
            return None;
        }
        let mut integer = cbor::take(&mut der, usize::from(header[1]))?;
        if integer[0] & 0x80 != 0 {
            return None;
        }
        if integer.len() > 1 && integer[0] == 0 {
            if integer[1] & 0x80 == 0 {
                return None;
            }
            integer = &integer[1..];
        }
        if integer.len() > 32 {
            return None;
        }
        slot[32 - integer.len()..].copy_from_slice(integer);
    }
    der.is_empty().then_some(signature)
}
