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
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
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
    /// Instance key version as written by Appwrite: a JSON string in current
    /// exports, but read from older documents as a number too.
    #[serde(deserialize_with = "version_string")]
    pub version: String,
}

/// `EncryptionKey::version()` is a string, but a historical export can carry the
/// version as a JSON number. Read either form as the same decimal string.
fn version_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct Version;

    impl<'de> Visitor<'de> for Version {
        type Value = String;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a key version string or integer")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(value.to_owned())
        }

        fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
            Ok(value)
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            Ok(value.to_string())
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(value.to_string())
        }
    }

    deserializer.deserialize_any(Version)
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
    use serde_json::json;
    use zeroize::Zeroizing;

    use super::{Legacy, Sealed, associated_data};

    fn envelope(version: serde_json::Value) -> serde_json::Value {
        json!({
            "data": "nsTalmgK8vWZ8Q==",
            "method": "aes-128-gcm",
            "iv": "000102030405060708090a0b",
            "tag": "cc34a0be46eb991071446d2ec8034d98",
            "version": version,
        })
    }

    #[test]
    fn database_envelope_round_trips_with_the_reference_shape() {
        let sealed = Legacy::seal("synthetic-test-key", "1", b"plain text").expect("seal");
        let encoded = serde_json::to_value(&sealed).expect("serialize");
        assert_eq!(encoded["method"], "aes-128-gcm");
        assert_eq!(encoded["version"], "1");
        assert_eq!(encoded["iv"].as_str().map(str::len), Some(24));
        assert_eq!(encoded["tag"].as_str().map(str::len), Some(32));
        assert_eq!(encoded["data"].as_str().map(|data| data.len() % 4), Some(0));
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

    /// A ciphertext produced by OpenSSL's AES-128-GCM (through Python's
    /// `cryptography`) with the filter's zero-padded/truncated key and 12-byte IV.
    /// Opening it here pins the envelope format and key handling to the reference.
    #[test]
    fn database_envelope_known_answer() {
        let envelope: Legacy = serde_json::from_value(envelope(json!("1"))).expect("envelope");
        let opened = envelope.open("synthetic-test-key").expect("open");
        assert_eq!(opened.as_slice(), b"plain text");
    }

    #[test]
    fn database_envelope_accepts_numeric_versions() {
        let numeric: Legacy = serde_json::from_value(envelope(json!(7))).expect("numeric version");
        assert_eq!(numeric.version, "7");
        let text: Legacy = serde_json::from_value(envelope(json!("7"))).expect("string version");
        assert_eq!(text.version, "7");
    }

    #[test]
    fn database_envelope_refuses_wrong_keys_tampering_and_other_methods() {
        let value = envelope(json!("1"));
        let envelope: Legacy = serde_json::from_value(value.clone()).expect("envelope");
        assert!(envelope.open("different-key").is_none());

        let mut tampered = value.clone();
        tampered["data"] = json!("nsTalmgK8vWZ8R==");
        let tampered: Legacy = serde_json::from_value(tampered).expect("envelope");
        assert!(tampered.open("synthetic-test-key").is_none());

        let mut tampered = value.clone();
        tampered["tag"] = json!("cc34a0be46eb991071446d2ec8034d99");
        let tampered: Legacy = serde_json::from_value(tampered).expect("envelope");
        assert!(tampered.open("synthetic-test-key").is_none());

        let mut other = value.clone();
        other["method"] = json!("aes-256-gcm");
        let other: Legacy = serde_json::from_value(other).expect("envelope");
        assert!(other.open("synthetic-test-key").is_none());

        let mut bad_tag = value.clone();
        bad_tag["tag"] = json!("00");
        let bad_tag: Legacy = serde_json::from_value(bad_tag).expect("envelope");
        assert!(bad_tag.open("synthetic-test-key").is_none());
    }

    /// `openssl_encrypt()` of the empty string is the 16-byte tag alone, and the
    /// filter stores `data` as an empty base64 string.
    #[test]
    fn database_envelope_round_trips_the_empty_string() {
        let empty: Legacy = serde_json::from_value(json!({
            "data": "",
            "method": "aes-128-gcm",
            "iv": "000102030405060708090a0b",
            "tag": "bbea6c844940d27b0888b4ee245cdda3",
            "version": "1",
        }))
        .expect("envelope");
        assert_eq!(empty.open("synthetic-test-key").expect("open").as_slice(), b"");

        let sealed = Legacy::seal("synthetic-test-key", "1", b"").expect("seal");
        assert!(sealed.open("synthetic-test-key").expect("open").is_empty());
    }

    #[test]
    fn database_envelope_refuses_an_empty_key() {
        assert!(Legacy::seal("", "1", b"value").is_none());
        assert!(Legacy::seal("synthetic-test-key", "1", b"value").is_some());
    }

    #[test]
    fn associated_data_is_the_record_identity() {
        assert_eq!(associated_data("p", "u", "purpose", "id"), br#"["p","u","purpose","id"]"#.to_vec());
        assert_ne!(associated_data("p", "u", "purpose", "id"), associated_data("p", "u", "purpose", "other"));
    }

    #[test]
    fn sealed_values_are_bound_to_their_record() {
        let context = associated_data("project", "user", "totp", "record");
        let sealed = Sealed::seal(3, "instance-key", &context, b"secret").expect("seal");
        assert_eq!(sealed.version, 3);
        assert_eq!(sealed.open("instance-key", &context).expect("open").as_slice(), b"secret");

        let wrong = associated_data("project", "other", "totp", "record");
        assert!(sealed.open("instance-key", &wrong).is_none());
        assert!(sealed.open("other-key", &context).is_none());

        let encoded = serde_json::to_string(&sealed).expect("serialize");
        let decoded: Sealed = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded.open("instance-key", &context).expect("open").as_slice(), b"secret");

        let mut tampered: serde_json::Value = serde_json::from_str(&encoded).expect("json");
        tampered["data"] = json!("AAAA");
        let tampered: Sealed = serde_json::from_value(tampered).expect("deserialize");
        assert!(tampered.open("instance-key", &context).is_none());
    }

    #[test]
    fn sealed_values_use_a_fresh_nonce() {
        let context = associated_data("project", "user", "purpose", "id");
        let first = Sealed::seal(1, "key", &context, b"same").expect("seal");
        let second = Sealed::seal(1, "key", &context, b"same").expect("seal");
        assert_ne!(
            serde_json::to_string(&first).expect("serialize"),
            serde_json::to_string(&second).expect("serialize")
        );
    }

    #[test]
    fn sealed_values_are_zeroizing() {
        let context = associated_data("project", "user", "purpose", "id");
        let sealed = Sealed::seal(1, "key", &context, b"secret").expect("seal");
        let opened: Zeroizing<Vec<u8>> = sealed.open("key", &context).expect("open");
        assert_eq!(opened.as_slice(), b"secret");
    }
}
