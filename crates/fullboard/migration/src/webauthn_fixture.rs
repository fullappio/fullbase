use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rsa::{RsaPrivateKey, pkcs8::DecodePrivateKey, traits::PublicKeyParts};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct Fixture {
    ceremony: Ceremony,
    challenge: Option<String>,
    fixed_challenge: Option<String>,
    handle: Option<String>,
    fixed_handle: Option<String>,
    key: u8,
    #[serde(default)]
    rsa: bool,
    rp_id: String,
    origin: String,
    #[serde(default)]
    counter: u32,
    #[serde(default)]
    backed_up: bool,
    #[serde(default)]
    backup_eligible: Option<bool>,
    #[serde(default)]
    skip_user_verification: bool,
    #[serde(default)]
    cross_origin: bool,
    #[serde(default)]
    top_origin: Option<String>,
    #[serde(default)]
    extensions: Option<BTreeMap<String, Value>>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Ceremony {
    Register,
    Authenticate,
}

impl Fixture {
    /// Structural check for the comparator's preflight pass.
    ///
    /// The preflight builds every request against placeholder captures, so a
    /// captured challenge or user handle is only a name there. Its decoded
    /// content is checked by [`Self::credential`] when the request really runs;
    /// fixed values are checked here because they are literals.
    pub fn validate(&self, captures: &BTreeMap<String, String>) -> Result<()> {
        match (&self.challenge, &self.fixed_challenge) {
            (Some(name), None) => {
                if !captures.contains_key(name) {
                    return Err("missing WebAuthn challenge capture".into());
                }
            }
            (None, Some(_)) => {}
            _ => return Err("WebAuthn fixture needs one challenge".into()),
        }
        if self.key == 0 || self.rp_id.is_empty() || self.origin.is_empty() {
            return Err("invalid synthetic WebAuthn fixture".into());
        }
        if matches!(self.ceremony, Ceremony::Authenticate) {
            match (&self.handle, &self.fixed_handle) {
                (Some(name), None) => {
                    if !captures.contains_key(name) {
                        return Err("missing WebAuthn user handle capture".into());
                    }
                }
                (None, Some(handle)) => validate_user_handle(handle)?,
                _ => return Err("WebAuthn assertion needs one test user handle".into()),
            }
        }
        Ok(())
    }

    pub fn credential(&self, captures: &BTreeMap<String, String>) -> Result<Value> {
        let challenge = match (&self.challenge, &self.fixed_challenge) {
            (Some(name), None) => captures.get(name).ok_or("missing WebAuthn challenge capture")?,
            (None, Some(challenge)) => challenge,
            _ => return Err("WebAuthn fixture needs one challenge".into()),
        };
        if self.key == 0 || self.rp_id.is_empty() || self.origin.is_empty() {
            return Err("invalid synthetic WebAuthn fixture".into());
        }
        let signing = TestKey::new(self.key, self.rsa)?;
        let registered = matches!(self.ceremony, Ceremony::Register);
        let client = ClientData {
            kind: if registered { "webauthn.create" } else { "webauthn.get" },
            challenge,
            origin: &self.origin,
            cross_origin: self.cross_origin,
            top_origin: self.top_origin.as_deref(),
        }
        .encode()?;
        let authenticator = self.authenticator_data(registered, &signing)?;
        let response = if registered {
            let attestation = attestation_object(&authenticator)?;
            json!({
                "clientDataJSON":URL_SAFE_NO_PAD.encode(client),
                "attestationObject":URL_SAFE_NO_PAD.encode(attestation),"transports":["internal"]
            })
        } else {
            let handle = match (&self.handle, &self.fixed_handle) {
                (Some(name), None) => captures.get(name).ok_or("missing WebAuthn user handle capture")?,
                (None, Some(handle)) => handle,
                _ => return Err("WebAuthn assertion needs one test user handle".into()),
            };
            validate_user_handle(handle)?;
            let mut signed = authenticator.clone();
            signed.extend(Sha256::digest(&client));
            let signature = signing.sign(&signed)?;
            json!({
                "clientDataJSON":URL_SAFE_NO_PAD.encode(client),
                "authenticatorData":URL_SAFE_NO_PAD.encode(authenticator),
                "signature":URL_SAFE_NO_PAD.encode(signature),"userHandle":handle,
            })
        };
        let id = URL_SAFE_NO_PAD.encode(fixture_id(self.key));
        Ok(json!({"id":id,"rawId":id,"type":"public-key","response":response,"clientExtensionResults":{}}))
    }

    fn authenticator_data(&self, registered: bool, signing: &TestKey) -> Result<Vec<u8>> {
        let mut data = Sha256::digest(self.rp_id.as_bytes()).to_vec();
        data.push(self.flags(registered)?);
        data.extend(self.counter.to_be_bytes());
        if registered {
            data.extend([0; 16]);
            let id = fixture_id(self.key);
            data.extend(u16::try_from(id.len())?.to_be_bytes());
            data.extend(id);
            signing.cose(&mut data)?;
        }
        if let Some(extensions) = self.extensions()? {
            data.extend(extensions);
        }
        Ok(data)
    }

    // WebAuthn Level 3 authenticator data flags. A backed-up credential is always backup eligible;
    // `backup_eligible` can only narrow the legacy `backed_up` flag.
    fn flags(&self, registered: bool) -> Result<u8> {
        let mut flags = 0x01;
        if !self.skip_user_verification {
            flags |= 0x04;
        }
        let eligible = self.backup_eligible.unwrap_or(self.backed_up);
        if self.backed_up && !eligible {
            return Err("backed-up WebAuthn fixture must be backup eligible".into());
        }
        if eligible {
            flags |= 0x08;
        }
        if self.backed_up {
            flags |= 0x10;
        }
        if registered {
            flags |= 0x40;
        }
        if self.extensions.is_some() {
            flags |= 0x80;
        }
        Ok(flags)
    }

    fn extensions(&self) -> Result<Option<Vec<u8>>> {
        let Some(entries) = &self.extensions else { return Ok(None) };
        let mut encoded = Vec::new();
        encode_head(&mut encoded, 5, entries.len() as u64);
        for (name, value) in entries {
            encode_text(&mut encoded, name);
            encode_value(&mut encoded, value)?;
        }
        Ok(Some(encoded))
    }
}

fn validate_user_handle(handle: &str) -> Result<()> {
    if crate::users::passkeys::decode(handle).is_none_or(|data| data.is_empty() || data.len() > 64) {
        return Err("invalid WebAuthn user handle".into());
    }
    Ok(())
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum Fault {
    Rp,
    Origin,
    UserVerification,
    Counter,
    CrossOrigin,
    TopOrigin,
    BackupEligibility,
}

#[cfg(test)]
impl Fixture {
    fn faulty(mut self, fault: Fault) -> Self {
        match fault {
            Fault::Rp => self.rp_id = "other.example.test".into(),
            Fault::Origin => self.origin = "http://other.localhost:8030".into(),
            Fault::UserVerification => self.skip_user_verification = true,
            Fault::Counter => self.counter = 1,
            Fault::CrossOrigin => self.cross_origin = true,
            Fault::TopOrigin => self.top_origin = Some("http://other.localhost:8030".into()),
            Fault::BackupEligibility => self.backup_eligible = Some(!self.backup_eligible.unwrap_or(self.backed_up)),
        }
        self
    }
}

struct ClientData<'a> {
    kind: &'a str,
    challenge: &'a str,
    origin: &'a str,
    cross_origin: bool,
    top_origin: Option<&'a str>,
}

impl ClientData<'_> {
    fn encode(&self) -> Result<Vec<u8>> {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            challenge: &'a str,
            origin: &'a str,
            cross_origin: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            top_origin: Option<&'a str>,
        }
        Ok(serde_json::to_vec(&Wire {
            kind: self.kind,
            challenge: self.challenge,
            origin: self.origin,
            cross_origin: self.cross_origin,
            top_origin: self.top_origin,
        })?)
    }
}

enum TestKey {
    Es256(SigningKey),
    Rs256(RsaPrivateKey),
}

impl TestKey {
    fn new(slot: u8, rsa: bool) -> Result<Self> {
        if rsa {
            // Public fixture material for the loopback parity runner.
            let key = include_bytes!("../fixtures/synthetic-passkey-rs256.pk8");
            return Ok(Self::Rs256(
                RsaPrivateKey::from_pkcs8_der(key).map_err(|_| "invalid local RSA fixture")?,
            ));
        }
        let mut scalar = [0; 32];
        scalar[31] = slot;
        Ok(Self::Es256(SigningKey::from_slice(&scalar).map_err(|_| "invalid synthetic passkey scalar")?))
    }

    fn cose(&self, buffer: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Es256(signing) => {
                // COSE_Key (RFC 9052 §7, RFC 9053 §7.1.1): {1 kty: 2 EC2, 3 alg: -7 ES256,
                // -1 crv: 1 P-256, -2 x: bstr, -3 y: bstr}. A negative label n is CBOR major 1, -1 - n.
                let point = signing.verifying_key().to_encoded_point(false);
                encode_head(buffer, 5, 5);
                encode_head(buffer, 0, 1);
                encode_head(buffer, 0, 2);
                encode_head(buffer, 0, 3);
                encode_head(buffer, 1, 6);
                encode_head(buffer, 1, 0);
                encode_head(buffer, 0, 1);
                encode_head(buffer, 1, 1);
                encode_bytes(buffer, point.x().ok_or("missing P-256 x coordinate")?);
                encode_head(buffer, 1, 2);
                encode_bytes(buffer, point.y().ok_or("missing P-256 y coordinate")?);
            }
            Self::Rs256(key) => {
                encode_head(buffer, 5, 4);
                encode_head(buffer, 0, 1);
                encode_head(buffer, 0, 3);
                encode_head(buffer, 0, 3);
                encode_head(buffer, 1, 256);
                encode_head(buffer, 1, 0);
                encode_bytes(buffer, &key.n().to_bytes_be());
                encode_head(buffer, 1, 1);
                encode_bytes(buffer, &key.e().to_bytes_be());
            }
        }
        Ok(())
    }

    fn sign(self, message: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Es256(signing) => {
                let signature: Signature = signing.try_sign(message).map_err(|_| "ES256 fixture signing failed")?;
                Ok(signature.to_der().as_bytes().to_vec())
            }
            Self::Rs256(key) => {
                use rsa::signature::SignatureEncoding;
                let signature = rsa::pkcs1v15::SigningKey::<Sha256>::new(key)
                    .try_sign(message)
                    .map_err(|_| "RS256 fixture signing failed")?;
                Ok(signature.to_vec())
            }
        }
    }
}

fn attestation_object(auth_data: &[u8]) -> Result<Vec<u8>> {
    let mut envelope = Vec::new();
    encode_head(&mut envelope, 5, 3);
    encode_text(&mut envelope, "fmt");
    encode_text(&mut envelope, "none");
    encode_text(&mut envelope, "attStmt");
    encode_head(&mut envelope, 5, 0);
    encode_text(&mut envelope, "authData");
    encode_bytes(&mut envelope, auth_data);
    Ok(envelope)
}

fn encode_head(buffer: &mut Vec<u8>, major: u8, value: u64) {
    let prefix = major << 5;
    match value {
        value @ 0..=23 => buffer.push(prefix | value as u8),
        value @ 24..=0xff => buffer.extend([prefix | 24, value as u8]),
        value @ 0x100..=0xffff => {
            buffer.push(prefix | 25);
            buffer.extend((value as u16).to_be_bytes());
        }
        value @ 0x1_0000..=0xffff_ffff => {
            buffer.push(prefix | 26);
            buffer.extend((value as u32).to_be_bytes());
        }
        value => {
            buffer.push(prefix | 27);
            buffer.extend(value.to_be_bytes());
        }
    }
}

fn encode_bytes(buffer: &mut Vec<u8>, data: &[u8]) {
    encode_head(buffer, 2, data.len() as u64);
    buffer.extend(data);
}

fn encode_text(buffer: &mut Vec<u8>, text: &str) {
    encode_head(buffer, 3, text.len() as u64);
    buffer.extend(text.as_bytes());
}

// Extension outputs are limited to the scalar shapes a relying party may echo back: booleans,
// integers, text and arrays of those. Anything else would make the authenticator data unparseable.
fn encode_value(buffer: &mut Vec<u8>, value: &Value) -> Result<()> {
    match value {
        Value::Bool(true) => buffer.push(0xf5),
        Value::Bool(false) => buffer.push(0xf4),
        Value::Null => buffer.push(0xf6),
        Value::Number(number) if number.is_u64() => encode_head(buffer, 0, number.as_u64().unwrap_or_default()),
        Value::Number(number) if number.is_i64() => {
            let value = number.as_i64().unwrap_or_default();
            encode_head(buffer, 1, value.unsigned_abs().wrapping_sub(1));
        }
        Value::String(text) => encode_text(buffer, text),
        Value::Array(items) => {
            encode_head(buffer, 4, items.len() as u64);
            for item in items {
                encode_value(buffer, item)?;
            }
        }
        Value::Object(entries) => {
            encode_head(buffer, 5, entries.len() as u64);
            for (name, value) in entries {
                encode_text(buffer, name);
                encode_value(buffer, value)?;
            }
        }
        _ => return Err("unsupported WebAuthn extension value".into()),
    }
    Ok(())
}

fn fixture_id(key: u8) -> [u8; 16] {
    let mut result = [0u8; 16];
    result[..15].copy_from_slice(b"local-passkey--");
    result[15] = key;
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{
        BigUint, RsaPublicKey,
        pkcs1v15::{Signature as RsaSignature, VerifyingKey as RsaVerifyingKey},
        signature::Verifier as _,
    };

    const CHALLENGE: &str = "Y2hhbGxlbmdl";
    const HANDLE: &str = "cmVnaXN0cmF0aW9uLWhhbmRsZQ";

    struct Expected {
        rp_id: &'static str,
        origin: &'static str,
        challenge: &'static str,
        user_verification: bool,
    }

    const EXPECTED: Expected = Expected {
        rp_id: "localhost",
        origin: "http://localhost:8030",
        challenge: CHALLENGE,
        user_verification: true,
    };

    #[derive(Debug, Clone, PartialEq)]
    enum Cbor {
        UInt(u64),
        Neg(i64),
        Bytes(Vec<u8>),
        Text(String),
        Array(Vec<Cbor>),
        Map(Vec<(Cbor, Cbor)>),
        Bool(bool),
        Null,
    }

    impl Cbor {
        fn get(&self, key: &Cbor) -> Option<&Cbor> {
            let Self::Map(entries) = self else { return None };
            entries.iter().find_map(|(name, value)| (name == key).then_some(value))
        }

        fn field(&self, name: &str) -> Option<&Cbor> {
            self.get(&Cbor::Text(name.to_owned()))
        }

        fn bytes(&self) -> Option<&[u8]> {
            let Self::Bytes(bytes) = self else { return None };
            Some(bytes)
        }

        fn text(&self) -> Option<&str> {
            let Self::Text(text) = self else { return None };
            Some(text)
        }

        fn uint(&self) -> Option<u64> {
            let Self::UInt(value) = self else { return None };
            Some(*value)
        }

        fn int(&self) -> Option<i64> {
            match self {
                Self::UInt(value) => i64::try_from(*value).ok(),
                Self::Neg(value) => Some(*value),
                _ => None,
            }
        }
    }

    fn parse_cbor(input: &[u8]) -> Result<(Cbor, &[u8])> {
        let (&first, mut rest) = input.split_first().ok_or("truncated CBOR")?;
        let major = first >> 5;
        let additional = first & 0x1f;
        let (value, tail): (u64, &[u8]) = match additional {
            0..=23 => (u64::from(additional), rest),
            24 => {
                let (&value, tail) = rest.split_first().ok_or("truncated CBOR length")?;
                (u64::from(value), tail)
            }
            25 => {
                let (bytes, tail) = rest.split_at_checked(2).ok_or("truncated CBOR length")?;
                (u64::from(u16::from_be_bytes(bytes.try_into()?)), tail)
            }
            26 => {
                let (bytes, tail) = rest.split_at_checked(4).ok_or("truncated CBOR length")?;
                (u64::from(u32::from_be_bytes(bytes.try_into()?)), tail)
            }
            27 => {
                let (bytes, tail) = rest.split_at_checked(8).ok_or("truncated CBOR length")?;
                (u64::from_be_bytes(bytes.try_into()?), tail)
            }
            _ => return Err("indefinite CBOR length".into()),
        };
        rest = tail;
        let value = match major {
            0 => Cbor::UInt(value),
            1 => Cbor::Neg(-1 - i64::try_from(value)?),
            2 => {
                let (bytes, tail) = rest.split_at_checked(value as usize).ok_or("truncated CBOR bytes")?;
                rest = tail;
                Cbor::Bytes(bytes.to_vec())
            }
            3 => {
                let (bytes, tail) = rest.split_at_checked(value as usize).ok_or("truncated CBOR text")?;
                rest = tail;
                Cbor::Text(String::from_utf8(bytes.to_vec())?)
            }
            4 => {
                let mut items = Vec::new();
                for _ in 0..value {
                    let (item, tail) = parse_cbor(rest)?;
                    items.push(item);
                    rest = tail;
                }
                Cbor::Array(items)
            }
            5 => {
                let mut entries = Vec::new();
                for _ in 0..value {
                    let (name, tail) = parse_cbor(rest)?;
                    let (item, tail) = parse_cbor(tail)?;
                    entries.push((name, item));
                    rest = tail;
                }
                Cbor::Map(entries)
            }
            7 => match value {
                20 => Cbor::Bool(false),
                21 => Cbor::Bool(true),
                22 => Cbor::Null,
                _ => return Err("unsupported CBOR simple value".into()),
            },
            _ => return Err("unsupported CBOR major type".into()),
        };
        Ok((value, rest))
    }

    fn fixture(value: Value) -> Fixture {
        serde_json::from_value(value).expect("synthetic WebAuthn fixture")
    }

    fn registration(rsa: bool) -> Fixture {
        fixture(json!({
            "ceremony":"register","challenge":"challenge","key":if rsa { 5 } else { 2 },"rsa":rsa,
            "rp_id":"localhost","origin":"http://localhost:8030","counter":0,
        }))
    }

    fn assertion(rsa: bool) -> Fixture {
        fixture(json!({
            "ceremony":"authenticate","challenge":"challenge","key":if rsa { 5 } else { 2 },"rsa":rsa,
            "rp_id":"localhost","origin":"http://localhost:8030","counter":1,"handle":"handle",
        }))
    }

    fn captures() -> BTreeMap<String, String> {
        BTreeMap::from([("challenge".into(), CHALLENGE.into()), ("handle".into(), HANDLE.into())])
    }

    fn raw_id(credential: &Value) -> Result<Vec<u8>> {
        Ok(URL_SAFE_NO_PAD
            .decode(credential["rawId"].as_str().ok_or("missing rawId")?)
            .map_err(|_| "invalid credential identifier")?)
    }

    fn client_data(credential: &Value, kind: &str, expected: &Expected) -> Result<Vec<u8>> {
        let bytes = URL_SAFE_NO_PAD
            .decode(credential["response"]["clientDataJSON"].as_str().ok_or("missing clientDataJSON")?)
            .map_err(|_| "invalid clientDataJSON")?;
        let value: Value = serde_json::from_slice(&bytes)?;
        let cross_origin = value["crossOrigin"].as_bool().ok_or("missing crossOrigin")?;
        if value["type"] != kind
            || value["challenge"] != expected.challenge
            || value["origin"] != expected.origin
            || cross_origin
            || value.get("topOrigin").is_some()
        {
            return Err("WebAuthn client data did not match the relying party expectations".into());
        }
        Ok(bytes)
    }

    struct AuthData<'a> {
        flags: u8,
        counter: u32,
        tail: &'a [u8],
    }

    fn parse_auth_data<'a>(input: &'a [u8], expected: &Expected, attested: bool) -> Result<AuthData<'a>> {
        if input.len() < 37 || input[..32] != Sha256::digest(expected.rp_id.as_bytes())[..] {
            return Err("WebAuthn relying party hash did not match".into());
        }
        let flags = input[32];
        let counter = u32::from_be_bytes(input[33..37].try_into()?);
        if flags & 0x01 == 0 {
            return Err("WebAuthn credential did not assert user presence".into());
        }
        if expected.user_verification && flags & 0x04 == 0 {
            return Err("WebAuthn credential did not assert user verification".into());
        }
        if (flags & 0x40 != 0) != attested {
            return Err("WebAuthn attested flag did not match the ceremony".into());
        }
        if flags & 0x10 != 0 && flags & 0x08 == 0 {
            return Err("WebAuthn backed-up flag requires backup eligibility".into());
        }
        Ok(AuthData { flags, counter, tail: &input[37..] })
    }

    fn extensions(data: &AuthData<'_>) -> Result<Option<Cbor>> {
        if data.flags & 0x80 == 0 {
            return if data.tail.is_empty() {
                Ok(None)
            } else {
                Err("WebAuthn authenticator data has unannounced extensions".into())
            };
        }
        let (map, rest) = parse_cbor(data.tail)?;
        if !rest.is_empty() || !matches!(map, Cbor::Map(_)) {
            return Err("WebAuthn extensions are not one CBOR map".into());
        }
        Ok(Some(map))
    }

    enum Cose {
        Es256 { x: Vec<u8>, y: Vec<u8> },
        Rs256 { n: Vec<u8>, e: Vec<u8> },
    }

    impl Cose {
        fn parse(value: &Cbor) -> Result<Self> {
            let key_type = value.get(&Cbor::UInt(1)).and_then(Cbor::uint);
            let algorithm = value.get(&Cbor::UInt(3)).and_then(Cbor::int);
            match (key_type, algorithm) {
                (Some(2), Some(-7)) => {
                    let x = value.get(&Cbor::Neg(-2)).and_then(Cbor::bytes).ok_or("missing P-256 x")?;
                    let y = value.get(&Cbor::Neg(-3)).and_then(Cbor::bytes).ok_or("missing P-256 y")?;
                    if x.len() != 32 || y.len() != 32 {
                        return Err("invalid P-256 coordinate length".into());
                    }
                    Ok(Self::Es256 { x: x.to_vec(), y: y.to_vec() })
                }
                (Some(3), Some(-257)) => {
                    let n = value.get(&Cbor::Neg(-1)).and_then(Cbor::bytes).ok_or("missing RSA modulus")?;
                    let e = value.get(&Cbor::Neg(-2)).and_then(Cbor::bytes).ok_or("missing RSA exponent")?;
                    if n.len() < 256 || e.is_empty() {
                        return Err("invalid RSA COSE key".into());
                    }
                    Ok(Self::Rs256 { n: n.to_vec(), e: e.to_vec() })
                }
                _ => Err("unsupported COSE key".into()),
            }
        }

        fn verify(&self, message: &[u8], signature: &[u8]) -> Result<()> {
            match self {
                Self::Es256 { x, y } => {
                    let point = p256::EncodedPoint::from_affine_coordinates(
                        p256::FieldBytes::from_slice(x),
                        p256::FieldBytes::from_slice(y),
                        false,
                    );
                    let key = p256::ecdsa::VerifyingKey::from_encoded_point(&point)
                        .map_err(|_| "invalid P-256 public key")?;
                    let signature =
                        p256::ecdsa::Signature::from_der(signature).map_err(|_| "invalid ES256 signature")?;
                    key.verify(message, &signature).map_err(|_| "ES256 signature did not verify")?;
                }
                Self::Rs256 { n, e } => {
                    let key = RsaPublicKey::new(BigUint::from_bytes_be(n), BigUint::from_bytes_be(e))?;
                    let signature =
                        RsaSignature::try_from(signature).map_err(|_| "invalid RS256 signature encoding")?;
                    RsaVerifyingKey::<Sha256>::new(key)
                        .verify(message, &signature)
                        .map_err(|_| "RS256 signature did not verify")?;
                }
            }
            Ok(())
        }
    }

    fn verify_registration(credential: &Value, expected: &Expected) -> Result<Cose> {
        client_data(credential, "webauthn.create", expected)?;
        let envelope = URL_SAFE_NO_PAD
            .decode(credential["response"]["attestationObject"].as_str().ok_or("missing attestationObject")?)
            .map_err(|_| "invalid attestationObject")?;
        let (object, rest) = parse_cbor(&envelope)?;
        if !rest.is_empty()
            || object.field("fmt").and_then(Cbor::text) != Some("none")
            || !matches!(object.field("attStmt"), Some(Cbor::Map(items)) if items.is_empty())
        {
            return Err("unsupported WebAuthn attestation".into());
        }
        let auth_data = object.field("authData").and_then(Cbor::bytes).ok_or("missing authData")?;
        let data = parse_auth_data(auth_data, expected, true)?;
        let mut tail = data.tail;
        if tail.len() < 18 {
            return Err("truncated attested credential data".into());
        }
        tail = &tail[16..];
        let length = u16::from_be_bytes(tail[..2].try_into()?) as usize;
        tail = &tail[2..];
        let id = tail.get(..length).ok_or("truncated credential identifier")?;
        if id != raw_id(credential)? {
            return Err("WebAuthn credential identifier did not match rawId".into());
        }
        let (public, rest) = parse_cbor(&tail[length..])?;
        let key = Cose::parse(&public)?;
        if !rest.is_empty() {
            return Err("WebAuthn credential public key has trailing bytes".into());
        }
        let data = AuthData { flags: data.flags, counter: data.counter, tail: rest };
        extensions(&data)?;
        Ok(key)
    }

    fn verify_assertion(
        credential: &Value,
        expected: &Expected,
        key: &Cose,
        stored_counter: u32,
        backup_eligible: bool,
    ) -> Result<(u32, bool)> {
        let client = client_data(credential, "webauthn.get", expected)?;
        let auth_data = URL_SAFE_NO_PAD
            .decode(credential["response"]["authenticatorData"].as_str().ok_or("missing authenticatorData")?)
            .map_err(|_| "invalid authenticatorData")?;
        let data = parse_auth_data(&auth_data, expected, false)?;
        let eligible = data.flags & 0x08 != 0;
        if eligible != backup_eligible {
            return Err("WebAuthn backup eligibility changed".into());
        }
        if !eligible && data.counter <= stored_counter && !(data.counter == 0 && stored_counter == 0) {
            return Err("WebAuthn signature counter did not increase".into());
        }
        extensions(&data)?;
        let mut message = auth_data.clone();
        message.extend(Sha256::digest(&client));
        let signature = URL_SAFE_NO_PAD
            .decode(credential["response"]["signature"].as_str().ok_or("missing signature")?)
            .map_err(|_| "invalid assertion signature")?;
        key.verify(&message, &signature)?;
        let handle = URL_SAFE_NO_PAD
            .decode(credential["response"]["userHandle"].as_str().ok_or("missing userHandle")?)
            .map_err(|_| "invalid user handle")?;
        let expected_handle = URL_SAFE_NO_PAD.decode(HANDLE).map_err(|_| "invalid fixture handle")?;
        if handle != expected_handle {
            return Err("WebAuthn user handle did not match".into());
        }
        Ok((data.counter, eligible))
    }

    #[test]
    fn webauthn_registration_builds_real_es256_cose_key() {
        let credential = registration(false).credential(&captures()).expect("ES256 registration");
        let Cose::Es256 { x, y } = verify_registration(&credential, &EXPECTED).expect("valid registration") else {
            panic!("expected an ES256 COSE key");
        };
        assert_eq!((x.len(), y.len()), (32, 32));
    }

    #[test]
    fn webauthn_registration_builds_real_rs256_cose_key() {
        let credential = registration(true).credential(&captures()).expect("RS256 registration");
        let Cose::Rs256 { n, e } = verify_registration(&credential, &EXPECTED).expect("valid registration") else {
            panic!("expected an RS256 COSE key");
        };
        assert_eq!(n.len(), 256);
        assert_eq!(e, vec![1, 0, 1]);
    }

    #[test]
    fn webauthn_assertion_signature_verifies_es256() {
        let registered = registration(false).credential(&captures()).expect("registration");
        let key = verify_registration(&registered, &EXPECTED).expect("valid registration");
        let credential = assertion(false).credential(&captures()).expect("assertion");
        let (counter, eligible) = verify_assertion(&credential, &EXPECTED, &key, 0, false).expect("valid assertion");
        assert_eq!((counter, eligible), (1, false));
    }

    #[test]
    fn webauthn_assertion_signature_verifies_rs256() {
        let registered = registration(true).credential(&captures()).expect("registration");
        let key = verify_registration(&registered, &EXPECTED).expect("valid registration");
        let credential = assertion(true).credential(&captures()).expect("assertion");
        let (counter, eligible) = verify_assertion(&credential, &EXPECTED, &key, 0, false).expect("valid assertion");
        assert_eq!((counter, eligible), (1, false));
    }

    #[test]
    fn webauthn_preflight_accepts_a_captured_handle_before_its_value_exists() {
        // The preflight only knows capture names and uses "value" placeholders.
        // The decoded handle is checked when the request really runs.
        let placeholders =
            BTreeMap::from([("challenge".to_owned(), "value".to_owned()), ("handle".to_owned(), "value".to_owned())]);
        let fixture = assertion(false);
        fixture.validate(&placeholders).expect("structural preflight");
        assert_eq!(
            fixture.credential(&placeholders).expect_err("placeholder is not a user handle").to_string(),
            "invalid WebAuthn user handle"
        );
    }

    #[test]
    fn webauthn_preflight_rejects_an_invalid_fixed_handle() {
        let fixture = fixture(json!({
            "ceremony":"authenticate","challenge":"challenge","key":2,
            "rp_id":"localhost","origin":"http://localhost:8030",
            "fixed_handle":"not-a-user-handle",
        }));
        assert!(fixture.validate(&captures()).is_err());
    }

    #[test]
    fn webauthn_preflight_rejects_an_undeclared_captured_handle() {
        let fixture = assertion(false);
        let challenge_only = BTreeMap::from([("challenge".to_owned(), CHALLENGE.to_owned())]);
        assert!(fixture.validate(&challenge_only).is_err());
    }

    #[test]
    fn webauthn_client_data_has_browser_shape() {
        let credential = registration(false).credential(&captures()).expect("registration");
        let client = URL_SAFE_NO_PAD
            .decode(credential["response"]["clientDataJSON"].as_str().expect("clientDataJSON"))
            .expect("base64");
        let value: Value = serde_json::from_slice(&client).expect("JSON");
        assert_eq!(
            value,
            json!({
                "type":"webauthn.create","challenge":CHALLENGE,"origin":"http://localhost:8030",
                "crossOrigin":false
            })
        );
    }

    #[test]
    fn webauthn_registration_extensions_are_encoded() {
        let mut fixture = registration(false);
        fixture.extensions = Some(BTreeMap::from([("credProtect".into(), json!(2))]));
        let credential = fixture.credential(&captures()).expect("registration");
        let envelope = URL_SAFE_NO_PAD
            .decode(credential["response"]["attestationObject"].as_str().expect("attestationObject"))
            .expect("base64");
        let (object, _) = parse_cbor(&envelope).expect("CBOR");
        let auth_data = object.field("authData").and_then(Cbor::bytes).expect("authData");
        assert_ne!(auth_data[32] & 0x80, 0);
        assert_eq!(auth_data[32] & 0x45, 0x45);
        let data = parse_auth_data(auth_data, &EXPECTED, true).expect("auth data");
        let (_, rest) = {
            let tail = &data.tail[16..];
            let length = u16::from_be_bytes(tail[..2].try_into().expect("length")) as usize;
            parse_cbor(&tail[2 + length..]).expect("COSE key")
        };
        let (map, rest) = parse_cbor(rest).expect("extensions");
        assert!(rest.is_empty());
        assert_eq!(
            map,
            Cbor::Map(vec![(Cbor::Text("credProtect".into()), Cbor::UInt(2))])
        );
    }

    #[test]
    fn webauthn_assertion_extensions_are_covered_by_the_signature() {
        let mut fixture = assertion(false);
        fixture.extensions = Some(BTreeMap::from([("hmacCreateSecret".into(), json!(true))]));
        let credential = fixture.credential(&captures()).expect("assertion");
        let registered = registration(false).credential(&captures()).expect("registration");
        let key = verify_registration(&registered, &EXPECTED).expect("valid registration");
        let authenticator = URL_SAFE_NO_PAD
            .decode(credential["response"]["authenticatorData"].as_str().expect("authenticatorData"))
            .expect("base64");
        let data = parse_auth_data(
            &authenticator,
            &EXPECTED,
            false,
        )
        .expect("auth data");
        let (map, rest) = parse_cbor(data.tail).expect("extensions");
        assert!(rest.is_empty());
        assert_eq!(
            map,
            Cbor::Map(vec![(Cbor::Text("hmacCreateSecret".into()), Cbor::Bool(true))])
        );
        verify_assertion(&credential, &EXPECTED, &key, 0, false).expect("valid assertion");

        let mut tampered = credential.clone();
        let authenticator = URL_SAFE_NO_PAD
            .decode(tampered["response"]["authenticatorData"].as_str().expect("authenticatorData"))
            .expect("base64");
        let mut bytes = authenticator;
        *bytes.last_mut().expect("extension byte") ^= 1;
        tampered["response"]["authenticatorData"] = json!(URL_SAFE_NO_PAD.encode(bytes));
        assert!(verify_assertion(&tampered, &EXPECTED, &key, 0, false).is_err());
    }

    #[test]
    fn webauthn_negative_bad_rp_is_rejected() {
        let credential = registration(false).faulty(Fault::Rp).credential(&captures()).expect("registration");
        assert!(verify_registration(&credential, &EXPECTED).is_err());
    }

    #[test]
    fn webauthn_negative_bad_origin_is_rejected() {
        let credential = registration(false).faulty(Fault::Origin).credential(&captures()).expect("registration");
        assert!(verify_registration(&credential, &EXPECTED).is_err());
    }

    #[test]
    fn webauthn_negative_missing_uv_is_rejected() {
        let credential = registration(false)
            .faulty(Fault::UserVerification)
            .credential(&captures())
            .expect("registration");
        assert!(verify_registration(&credential, &EXPECTED).is_err());
    }

    #[test]
    fn webauthn_negative_regressed_counter_is_rejected() {
        let registered = registration(false).credential(&captures()).expect("registration");
        let key = verify_registration(&registered, &EXPECTED).expect("valid registration");
        let credential = assertion(false).faulty(Fault::Counter).credential(&captures()).expect("assertion");
        assert!(verify_assertion(&credential, &EXPECTED, &key, 2, false).is_err());
    }

    #[test]
    fn webauthn_negative_cross_origin_is_rejected() {
        let credential = registration(false).faulty(Fault::CrossOrigin).credential(&captures()).expect("registration");
        assert!(verify_registration(&credential, &EXPECTED).is_err());
    }

    #[test]
    fn webauthn_negative_top_origin_is_rejected() {
        let credential = registration(false).faulty(Fault::TopOrigin).credential(&captures()).expect("registration");
        assert!(verify_registration(&credential, &EXPECTED).is_err());
    }

    #[test]
    fn webauthn_negative_backup_eligibility_change_is_rejected() {
        let credential = registration(false).credential(&captures()).expect("registration");
        let key = verify_registration(&credential, &EXPECTED).expect("valid registration");
        let assertion = assertion(false).faulty(Fault::BackupEligibility).credential(&captures()).expect("assertion");
        assert!(verify_assertion(&assertion, &EXPECTED, &key, 0, false).is_err());
    }

    #[test]
    fn webauthn_negative_tampered_signature_is_rejected() {
        let registered = registration(false).credential(&captures()).expect("registration");
        let key = verify_registration(&registered, &EXPECTED).expect("valid registration");
        let mut credential = assertion(false).credential(&captures()).expect("assertion");
        let signature = URL_SAFE_NO_PAD
            .decode(credential["response"]["signature"].as_str().expect("signature"))
            .expect("base64");
        let mut signature = signature;
        signature[0] ^= 1;
        credential["response"]["signature"] = json!(URL_SAFE_NO_PAD.encode(signature));
        assert!(verify_assertion(&credential, &EXPECTED, &key, 0, false).is_err());
    }

    #[test]
    fn webauthn_negative_wrong_challenge_is_rejected() {
        let credential = registration(false).credential(&captures()).expect("registration");
        let expected = Expected { challenge: "b3RoZXItY2hhbGxlbmdl", ..EXPECTED };
        assert!(verify_registration(&credential, &expected).is_err());
    }

    #[test]
    fn webauthn_backed_up_without_eligibility_is_invalid() {
        let mut fixture = registration(false);
        fixture.backed_up = true;
        fixture.backup_eligible = Some(false);
        assert!(fixture.credential(&captures()).is_err());
    }
}
