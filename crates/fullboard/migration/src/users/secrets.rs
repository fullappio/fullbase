use std::env;

use serde_json::Value;
use utopia_auth::secrets::{Legacy, Sealed, associated_data};

use crate::Result;

pub(crate) fn decoded_text(value: &Value) -> Result<String> {
    let envelope: Legacy = match value {
        Value::String(value) if value.trim_start().starts_with('{') => {
            serde_json::from_str(value).map_err(|_| "invalid historical encryption envelope")?
        }
        Value::String(value) => return Ok(value.clone()),
        Value::Object(_) => {
            serde_json::from_value(value.clone()).map_err(|_| "invalid historical encryption envelope")?
        }
        _ => return Err("invalid historical credential value".into()),
    };
    let key = env::var(format!("_APP_OPENSSL_KEY_V{}", envelope.version))
        .map_err(|_| format!("missing historical encryption key version {}", envelope.version))?;
    let secret = envelope.open(&key).ok_or("historical credential could not be decrypted")?;
    String::from_utf8(secret.to_vec()).map_err(|_| "invalid historical credential encoding".into())
}

pub(crate) fn is_sha256_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Historical session, token, invitation and device secrets are stored as a
/// SHA-256 digest. A clear value in one of those slots is refused rather than
/// silently written back as if it were already hashed.
pub(crate) fn decoded_digest(value: &Value) -> Result<String> {
    let text = decoded_text(value)?;
    if !is_sha256_digest(&text) {
        return Err("expected the stored SHA-256 digest, not a plaintext secret".into());
    }
    Ok(text.to_ascii_lowercase())
}

pub(crate) fn seal(project: &str, user: &str, purpose: &str, id: &str, value: &str) -> Result<String> {
    let version: u32 = env::var("_APP_OPENSSL_KEY_CURRENT")
        .unwrap_or_else(|_| "1".to_owned())
        .parse()
        .map_err(|_| "invalid current encryption key version")?;
    let key = env::var(format!("_APP_OPENSSL_KEY_V{version}"))
        .map_err(|_| format!("missing current encryption key version {version}"))?;
    if key.is_empty() || key == "your-secret-key" {
        return Err("a configured instance key is required for imported authentication secrets".into());
    }
    let ctx = associated_data(project, user, purpose, id);
    let secret = Sealed::seal(version, &key, &ctx, value.as_bytes())
        .ok_or("could not re-encrypt imported authentication data")?;
    Ok(serde_json::to_string(&secret)?)
}
