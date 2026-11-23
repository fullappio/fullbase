use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use rsa::{RsaPrivateKey, pkcs8::DecodePrivateKey, traits::PublicKeyParts};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;

#[derive(Deserialize)]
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
    skip_user_verification: bool,
    #[serde(default)]
    cross_origin: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Ceremony {
    Register,
    Authenticate,
}

impl Fixture {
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
        let client = json!({
            "type": if registered { "webauthn.create" } else { "webauthn.get" },
            "challenge":challenge,"origin":self.origin,"crossOrigin":self.cross_origin,
        })
        .to_string();
        let mut auth_data = Sha256::digest(self.rp_id.as_bytes()).to_vec();
        let mut flags = 0x01;
        if !self.skip_user_verification {
            flags |= 0x04;
        }
        if self.backed_up {
            flags |= 0x18;
        }
        if registered {
            flags |= 0x40;
        }
        auth_data.push(flags);
        auth_data.extend(self.counter.to_be_bytes());
        let id = fixture_id(self.key);
        let response = if registered {
            auth_data.extend([0; 16]);
            auth_data.extend((id.len() as u16).to_be_bytes());
            auth_data.extend(id);
            signing.cose(&mut auth_data)?;
            let mut attestation = vec![0xa3, 0x63, b'f', b'm', b't', 0x64, b'n', b'o', b'n', b'e'];
            attestation.extend(b"\x67attStmt");
            attestation.push(0xa0);
            attestation.extend(b"\x68authData");
            bytes(&mut attestation, &auth_data)?;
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
            let mut signed = auth_data.clone();
            signed.extend(Sha256::digest(client.as_bytes()));
            let signature = signing.sign(&signed)?;
            json!({
                "clientDataJSON":URL_SAFE_NO_PAD.encode(client),
                "authenticatorData":URL_SAFE_NO_PAD.encode(auth_data),
                "signature":URL_SAFE_NO_PAD.encode(signature),"userHandle":handle,
            })
        };
        let id = URL_SAFE_NO_PAD.encode(id);
        Ok(json!({"id":id,"rawId":id,"type":"public-key","response":response,"clientExtensionResults":{}}))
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
            return Ok(Self::Rs256(RsaPrivateKey::from_pkcs8_der(key).map_err(|_| "invalid local RSA fixture")?));
        }
        let mut scalar = [0; 32];
        scalar[31] = slot;
        Ok(Self::Es256(SigningKey::from_slice(&scalar).map_err(|_| "invalid synthetic passkey scalar")?))
    }

    fn cose(&self, buffer: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Es256(signing) => {
                let point = signing.verifying_key().to_encoded_point(false);
                buffer.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21]);
                bytes(buffer, point.x().ok_or("missing P-256 x coordinate")?)?;
                buffer.push(0x22);
                bytes(buffer, point.y().ok_or("missing P-256 y coordinate")?)?;
            }
            Self::Rs256(key) => {
                buffer.extend([0xa4, 0x01, 0x03, 0x03, 0x39, 0x01, 0x00, 0x20]);
                bytes(buffer, &key.n().to_bytes_be())?;
                buffer.push(0x21);
                bytes(buffer, &key.e().to_bytes_be())?;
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

fn bytes(buffer: &mut Vec<u8>, data: &[u8]) -> Result<()> {
    match data.len() {
        length @ 0..=23 => buffer.push(0x40 | length as u8),
        length @ 24..=255 => buffer.extend([0x58, length as u8]),
        length => {
            buffer.push(0x59);
            buffer.extend(u16::try_from(length)?.to_be_bytes());
        }
    }
    buffer.extend(data);
    Ok(())
}

fn fixture_id(key: u8) -> [u8; 16] {
    let mut result = [0u8; 16];
    result[..15].copy_from_slice(b"local-passkey--");
    result[15] = key;
    result
}
