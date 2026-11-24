//! Encryption at rest for bucket files.
//!
//! This is the reference's segmented envelope (`Utopia\Storage\Cipher`,
//! `aes-256-gcm-segmented`), byte for byte:
//!
//! - every file has its own random 32-byte key, wrapped with the instance key
//!   `_APP_OPENSSL_KEY_V{version}` (its SHA-256 digest) and kept beside the
//!   object, never in the API model;
//! - plaintext is cut into 64 KiB segments and each one is stored as
//!   `nonce (12) | ciphertext | tag (16)`, authenticated with
//!   `version (1) | segment index (u64 big endian) | last (1)`, so segments
//!   cannot be swapped, reordered or cut off;
//! - a stored object is encrypted exactly when its own metadata carries the
//!   envelope, so a bucket policy change never changes how old objects are
//!   read.
//!
//! The envelope lives in the R2 object's custom metadata:
//! `open-ssl-cipher` mirrors `openSSLCipher`, `open-ssl-key` mirrors
//! `metadata.encryption.key` and `open-ssl-version` mirrors
//! `metadata.encryption.version`. Objects without it - imported files and
//! files stored before this path existed - are served as plaintext.
//!
//! Ordering follows the reference: strip metadata, then compress, then
//! encrypt. Reading reverses it: decrypt, then decompress. `sizeOriginal`
//! and `signature` describe the plaintext; `sizeActual` describes the
//! encrypted object.
//!
//! AES-256-GCM comes from the platform Web Crypto API, the same primitive the
//! reference uses through OpenSSL, so no native dependency is added.

use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use worker::{
    Env, Error, Result,
    js_sys::{Array, JSON, Object, Reflect, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::public_keys::subtle;

/// Cipher name, written beside the object and checked on read.
pub(crate) const CIPHER: &str = "aes-256-gcm-segmented";

/// Plaintext bytes per segment.
pub(crate) const SEGMENT: u64 = 65_536;

const NONCE: usize = 12;
const TAG: usize = 16;

/// Bytes every segment adds to the object: nonce and authentication tag.
pub(crate) const OVERHEAD: u64 = (NONCE + TAG) as u64;

const VERSION: u8 = 1;

const METADATA_CIPHER: &str = "open-ssl-cipher";
const METADATA_KEY: &str = "open-ssl-key";
const METADATA_VERSION: &str = "open-ssl-version";

/// Number of segments a plaintext of `size` bytes occupies; an empty file is one segment.
pub(crate) fn segments(size: u64) -> u64 {
    size.div_ceil(SEGMENT).max(1)
}

/// Encrypted size of a plaintext of `size` bytes, as recorded in `sizeActual`.
pub(crate) fn size(size: u64) -> u64 {
    size + segments(size) * OVERHEAD
}

/// Encrypted offset of segment `index`.
pub(crate) fn offset(index: u64) -> u64 {
    index * (SEGMENT + OVERHEAD)
}

/// Instance key version new objects are encrypted with.
pub(crate) fn current_version(env: &Env) -> String {
    env.var("_APP_OPENSSL_KEY_CURRENT")
        .ok()
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "1".to_owned())
}

/// The current instance key, as the reference derives it: the SHA-256 digest of
/// `_APP_OPENSSL_KEY_V{version}`. `None` when the deployment has no key, which
/// the reference reports as a server error instead of storing plaintext.
pub(crate) fn master_key(env: &Env) -> Option<(String, Vec<u8>)> {
    let version = current_version(env);
    let master = master_key_for(env, &version)?;
    Some((version, master))
}

fn master_key_for(env: &Env, version: &str) -> Option<Vec<u8>> {
    // Match `auth_secrets::instance_key`: an unset, empty or shipped default
    // key must never protect file data. Treat all of them as "no key" so the
    // upload path fails closed with `encryption_key_missing`.
    let secret = env
        .var(&format!("_APP_OPENSSL_KEY_V{version}"))
        .ok()
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty() && value != "your-secret-key")?;
    Some(Sha256::digest(secret.as_bytes()).to_vec())
}

/// Error message the reference returns when encryption is requested without a key.
pub(crate) fn key_missing_message(env: &Env) -> String {
    format!(
        "Encryption key is not configured. Please configure _APP_OPENSSL_KEY_V{} in .env file.",
        current_version(env)
    )
}

/// A file key and the envelope stored beside its object.
pub(crate) struct Envelope {
    key: Vec<u8>,
    wrapped: String,
    version: String,
}

impl Envelope {
    /// A new file key, wrapped with the current instance key.
    pub(crate) async fn create(env: &Env) -> Result<Self> {
        let Some((version, master)) = master_key(env) else {
            return Err(Error::RustError(key_missing_message(env)));
        };
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|error| Error::RustError(error.to_string()))?;
        let wrapped = wrap(&master, &key).await?;
        Ok(Self { key: key.to_vec(), wrapped, version })
    }

    /// The envelope of a stored object, or `None` for a plaintext object.
    pub(crate) async fn open(env: &Env, metadata: &HashMap<String, String>) -> Result<Option<Self>> {
        let Some(stored) = metadata.get(METADATA_CIPHER) else { return Ok(None) };
        if stored != CIPHER {
            return Err(Error::RustError(format!("unsupported stored cipher `{stored}`")));
        }
        let key = metadata.get(METADATA_KEY).ok_or_else(|| Error::RustError("missing file key".into()))?;
        let version = metadata.get(METADATA_VERSION).ok_or_else(|| Error::RustError("missing key version".into()))?;
        let master = master_key_for(env, version).ok_or_else(|| {
            Error::RustError(format!(
                "Unable to unwrap the file key. Please check _APP_OPENSSL_KEY_V{version} in .env file."
            ))
        })?;
        let key = unwrap(&master, key).await?;
        Ok(Some(Self { key, wrapped: metadata[METADATA_KEY].clone(), version: version.to_owned() }))
    }

    /// The custom metadata that marks the object as encrypted.
    pub(crate) fn fields(&self) -> HashMap<String, String> {
        HashMap::from([
            (METADATA_CIPHER.to_owned(), CIPHER.to_owned()),
            (METADATA_KEY.to_owned(), self.wrapped.clone()),
            (METADATA_VERSION.to_owned(), self.version.clone()),
        ])
    }

    /// The envelope fields stored with a multipart upload row. The raw file
    /// key is wrapped before it reaches D1, exactly as it is beside R2.
    pub(crate) fn fields_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.fields())?)
    }

    /// Re-open the envelope saved for an in-progress multipart upload.
    pub(crate) async fn open_stored(env: &Env, stored: &str) -> Result<Option<Self>> {
        if stored.is_empty() {
            return Ok(None);
        }
        let fields: HashMap<String, String> = serde_json::from_str(stored)?;
        Self::open(env, &fields).await
    }

    /// Encrypt data that starts at segment `index`.
    pub(crate) async fn encrypt(&self, data: &[u8], index: u64, last: bool) -> Result<Vec<u8>> {
        let (subtle, key) = self.session().await?;
        let cipher = Cipher { subtle: &subtle, key: &key };
        let count = segments(data.len() as u64);
        let mut output = Vec::with_capacity(size(data.len() as u64) as usize);
        for segment in 0..count {
            let start = (segment * SEGMENT) as usize;
            let end = ((segment + 1) * SEGMENT).min(data.len() as u64) as usize;
            let mut nonce = [0u8; NONCE];
            getrandom::fill(&mut nonce).map_err(|error| Error::RustError(error.to_string()))?;
            let encrypted = cipher
                .run(false, &data[start..end], &nonce, &aad(index + segment, last && segment == count - 1))
                .await?;
            output.extend_from_slice(&nonce);
            output.extend_from_slice(&encrypted);
        }
        Ok(output)
    }

    /// Decrypt whole segments that start at segment `index`.
    pub(crate) async fn decrypt(&self, data: &[u8], index: u64, last: bool) -> Result<Vec<u8>> {
        let (subtle, key) = self.session().await?;
        let cipher = Cipher { subtle: &subtle, key: &key };
        let block = SEGMENT as usize + NONCE + TAG;
        let count = data.len().div_ceil(block).max(1);
        let mut output = Vec::with_capacity(data.len());
        for segment in 0..count {
            let start = segment * block;
            let end = (start + block).min(data.len());
            let stored = &data[start..end];
            let final_segment = segment == count - 1;
            if stored.len() < NONCE + TAG || ((!final_segment || !last) && stored.len() != block) {
                return Err(Error::RustError(format!("segment {} is truncated", index + segment as u64)));
            }
            let decrypted = cipher
                .run(true, &stored[NONCE..], &stored[..NONCE], &aad(index + segment as u64, last && final_segment))
                .await?;
            output.extend_from_slice(&decrypted);
        }
        Ok(output)
    }

    /// Decrypt a whole stored object.
    pub(crate) async fn decrypt_all(&self, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt(data, 0, true).await
    }

    async fn session(&self) -> Result<(web_sys::SubtleCrypto, web_sys::CryptoKey)> {
        let subtle = subtle().ok_or_else(|| Error::RustError("Web Crypto is unavailable".into()))?;
        let algorithm = object(&serde_json::json!({ "name": "AES-GCM" }))?;
        let material: Object = Uint8Array::from(self.key.as_slice()).unchecked_into();
        let usages = Array::of2(&JsValue::from_str("encrypt"), &JsValue::from_str("decrypt"));
        let promise = subtle.import_key_with_object("raw", &material, &algorithm, false, &usages).map_err(js)?;
        let key = JsFuture::from(promise).await.map_err(js)?.unchecked_into();
        Ok((subtle, key))
    }
}

/// One AES-256-GCM operation holder: the algorithm object is reused so a
/// multi-segment file only builds one per call.
struct Cipher<'a> {
    subtle: &'a web_sys::SubtleCrypto,
    key: &'a web_sys::CryptoKey,
}

impl Cipher<'_> {
    async fn run(&self, decrypt: bool, input: &[u8], nonce: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let algorithm = Object::new();
        Reflect::set(&algorithm, &JsValue::from_str("name"), &JsValue::from_str("AES-GCM")).map_err(js)?;
        Reflect::set(&algorithm, &JsValue::from_str("iv"), &Uint8Array::from(nonce)).map_err(js)?;
        Reflect::set(&algorithm, &JsValue::from_str("additionalData"), &Uint8Array::from(aad)).map_err(js)?;
        Reflect::set(&algorithm, &JsValue::from_str("tagLength"), &JsValue::from_f64(128.0)).map_err(js)?;
        let data = Uint8Array::from(input);
        let promise = if decrypt {
            self.subtle.decrypt_with_object_and_js_u8_array(&algorithm, self.key, &data)
        } else {
            self.subtle.encrypt_with_object_and_js_u8_array(&algorithm, self.key, &data)
        }
        .map_err(js)?;
        let output = JsFuture::from(promise).await.map_err(js)?;
        Ok(Uint8Array::new(&output).to_vec())
    }
}

fn aad(index: u64, last: bool) -> Vec<u8> {
    let mut value = Vec::with_capacity(10);
    value.push(VERSION);
    value.extend_from_slice(&index.to_be_bytes());
    value.push(u8::from(last));
    value
}

/// Wrap a file key with the master key digest: `nonce | ciphertext | tag`, base64.
async fn wrap(master: &[u8], key: &[u8]) -> Result<String> {
    let (subtle, imported) = import(master).await?;
    let cipher = Cipher { subtle: &subtle, key: &imported };
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).map_err(|error| Error::RustError(error.to_string()))?;
    let encrypted = cipher.run(false, key, &nonce, CIPHER.as_bytes()).await?;
    let mut wrapped = Vec::with_capacity(NONCE + encrypted.len());
    wrapped.extend_from_slice(&nonce);
    wrapped.extend_from_slice(&encrypted);
    Ok(STANDARD.encode(wrapped))
}

/// Restore a file key from a wrapped envelope.
async fn unwrap(master: &[u8], wrapped: &str) -> Result<Vec<u8>> {
    let wrapped = STANDARD.decode(wrapped).map_err(|_| Error::RustError("invalid wrapped file key".into()))?;
    if wrapped.len() != NONCE + 32 + TAG {
        return Err(Error::RustError("invalid wrapped file key length".into()));
    }
    let (subtle, imported) = import(master).await?;
    let cipher = Cipher { subtle: &subtle, key: &imported };
    let key = cipher.run(true, &wrapped[NONCE..], &wrapped[..NONCE], CIPHER.as_bytes()).await?;
    if key.len() != 32 {
        return Err(Error::RustError("invalid file key length".into()));
    }
    Ok(key)
}

async fn import(material: &[u8]) -> Result<(web_sys::SubtleCrypto, web_sys::CryptoKey)> {
    let subtle = subtle().ok_or_else(|| Error::RustError("Web Crypto is unavailable".into()))?;
    let algorithm = object(&serde_json::json!({ "name": "AES-GCM" }))?;
    let data: Object = Uint8Array::from(material).unchecked_into();
    let usages = Array::of2(&JsValue::from_str("encrypt"), &JsValue::from_str("decrypt"));
    let promise = subtle.import_key_with_object("raw", &data, &algorithm, false, &usages).map_err(js)?;
    let key = JsFuture::from(promise).await.map_err(js)?.unchecked_into();
    Ok((subtle, key))
}

fn object(value: &serde_json::Value) -> Result<Object> {
    JSON::parse(&serde_json::to_string(value)?).map_err(js)?.dyn_into().map_err(js)
}

fn js(value: JsValue) -> Error {
    Error::RustError(format!("Web Crypto failed: {value:?}"))
}
