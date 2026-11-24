//! Versioned encryption for persistent authentication material.

use aes_gcm::{
    Aes128Gcm, Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_PAD_INDIFFERENT},
};
use data_encoding::HEXLOWER_PERMISSIVE;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// An authentication secret encrypted with a Cloudflare Worker secret binding.
#[derive(Serialize, Deserialize)]
pub struct Sealed {
    /// Instance key version, used to open the record after rotation.
    pub version: u32,
    nonce: String,
    data: String,
}

/// The AES-128-GCM envelope emitted by the Appwrite database filter.
#[derive(Deserialize, Serialize)]
pub struct Legacy {
    data: String,
    method: String,
    iv: String,
    tag: String,
    /// Instance key version as written by Appwrite.
    pub version: String,
}

fn derive_key(secret: &str) -> Zeroizing<[u8; 32]> {
    let mut hash = Sha256::new();
    hash.update(b"appwrite cloudflare auth storage v1\0");
    hash.update(secret.as_bytes());
    Zeroizing::new(hash.finalize().into())
}

/// Constrains a sealed value to its project, user, purpose and record ID.
pub fn associated_data(project: &str, user: &str, purpose: &str, id: &str) -> Vec<u8> {
    serde_json::to_vec(&[project, user, purpose, id]).expect("record identity is serializable")
}

impl Sealed {
    /// Encrypts a secret, generating a fresh nonce, or returns `None` if encryption fails.
    pub fn seal(version: u32, secret: &str, context: &[u8], value: &[u8]) -> Option<Self> {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).ok()?;
        let cipher = Aes256Gcm::new_from_slice(derive_key(secret).as_ref()).ok()?;
        let data = cipher.encrypt(&Nonce::from(nonce), Payload { msg: value, aad: context }).ok()?;
        Some(Self { version, nonce: STANDARD.encode(nonce), data: STANDARD.encode(data) })
    }

    /// Opens a value only with the original instance key and record identity.
    pub fn open(&self, secret: &str, context: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let nonce: [u8; 12] = STANDARD.decode(&self.nonce).ok()?.try_into().ok()?;
        let data = STANDARD.decode(&self.data).ok()?;
        let cipher = Aes256Gcm::new_from_slice(derive_key(secret).as_ref()).ok()?;
        let data = cipher.decrypt(&Nonce::from(nonce), Payload { msg: &data, aad: context }).ok()?;
        Some(Zeroizing::new(data))
    }
}

impl Legacy {
    /// Encrypts a value exactly like the Appwrite database filter, using PHP's zero-padded or
    /// truncated AES key and a fresh 12-byte nonce.
    pub fn seal(secret: &str, version: &str, value: &[u8]) -> Option<Self> {
        if secret.is_empty() {
            return None;
        }
        let mut key = Zeroizing::new([0; 16]);
        let size = key.len().min(secret.len());
        key[..size].copy_from_slice(&secret.as_bytes()[..size]);
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).ok()?;
        let cipher = Aes128Gcm::new_from_slice(key.as_ref()).ok()?;
        let mut data = cipher.encrypt(&Nonce::from(nonce), value).ok()?;
        if data.len() < 16 {
            return None;
        }
        let tag = data.split_off(data.len() - 16);
        Some(Self {
            data: STANDARD.encode(data),
            method: "aes-128-gcm".to_owned(),
            iv: HEXLOWER_PERMISSIVE.encode(&nonce),
            tag: HEXLOWER_PERMISSIVE.encode(&tag),
            version: version.to_owned(),
        })
    }

    /// Opens a database-filter export with PHP's zero-padded or truncated AES key.
    pub fn open(&self, secret: &str) -> Option<Zeroizing<Vec<u8>>> {
        if self.method != "aes-128-gcm" || secret.is_empty() {
            return None;
        }
        let mut key = Zeroizing::new([0; 16]);
        let size = key.len().min(secret.len());
        key[..size].copy_from_slice(&secret.as_bytes()[..size]);
        let nonce: [u8; 12] = HEXLOWER_PERMISSIVE.decode(self.iv.as_bytes()).ok()?.try_into().ok()?;
        let tag = HEXLOWER_PERMISSIVE.decode(self.tag.as_bytes()).ok()?;
        if tag.len() != 16 {
            return None;
        }
        let mut data = STANDARD_PAD_INDIFFERENT.decode(&self.data).ok()?;
        data.extend(tag);
        let cipher = Aes128Gcm::new_from_slice(key.as_ref()).ok()?;
        cipher.decrypt(&Nonce::from(nonce), data.as_slice()).ok().map(Zeroizing::new)
    }
}

#[cfg(test)]
mod tests {
    use super::Legacy;

    #[test]
    fn database_envelope_round_trips_with_the_reference_shape() {
        let sealed = Legacy::seal("synthetic-test-key", "1", b"plain text").expect("seal");
        let encoded = serde_json::to_value(&sealed).expect("serialize");
        assert_eq!(encoded["method"], "aes-128-gcm");
        assert_eq!(encoded["version"], "1");
        assert_eq!(encoded["iv"].as_str().map(str::len), Some(24));
        assert_eq!(encoded["tag"].as_str().map(str::len), Some(32));
        let opened = sealed.open("synthetic-test-key").expect("open");
        assert_eq!(opened.as_slice(), b"plain text");
    }

    #[test]
    fn database_envelope_uses_a_fresh_nonce_per_value() {
        let first = Legacy::seal("synthetic-test-key", "1", b"same").expect("seal");
        let second = Legacy::seal("synthetic-test-key", "1", b"same").expect("seal");
        assert_ne!(
            serde_json::to_string(&first).expect("serialize"),
            serde_json::to_string(&second).expect("serialize")
        );
    }
}
