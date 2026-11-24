use utopia_auth::secrets::{Sealed, associated_data};
use worker::{Env, Error, Result};

/// A sealed authentication secret is a few hundred bytes; anything larger is a
/// corrupt or hostile row, and decrypting it would only allocate for nothing.
const MAX_SEALED_LEN: usize = 16 * 1024;

pub fn seal(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    let version = current_version(env);
    let context = associated_data(project, user, purpose, record);
    let sealed = Sealed::seal(version, &instance_key(env, version)?, &context, value.as_bytes())
        .ok_or_else(|| Error::RustError("could not encrypt authentication secret".into()))?;
    Ok(serde_json::to_string(&sealed)?)
}

pub fn open(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    if value.len() > MAX_SEALED_LEN {
        return Err(invalid());
    }
    let sealed: Sealed = serde_json::from_str(value).map_err(|_| invalid())?;
    // Versions start at 1; a sealed value that names version 0 was not written
    // by this platform and must not select an unexpected instance key.
    if sealed.version == 0 {
        return Err(invalid());
    }
    let context = associated_data(project, user, purpose, record);
    let value = sealed.open(&instance_key(env, sealed.version)?, &context).ok_or_else(invalid)?;
    String::from_utf8(value.to_vec()).map_err(|_| invalid())
}

pub(crate) fn instance_key(env: &Env, version: u32) -> Result<String> {
    env.secret(&format!("_APP_OPENSSL_KEY_V{version}"))
        .ok()
        .map(|key| key.to_string())
        .filter(|key| !key.is_empty() && key != "your-secret-key")
        .ok_or_else(|| Error::RustError("authentication encryption key is unavailable".into()))
}

fn current_version(env: &Env) -> u32 {
    env.var("_APP_OPENSSL_KEY_CURRENT")
        .ok()
        .and_then(|value| value.to_string().parse().ok())
        .filter(|version| *version > 0)
        .unwrap_or(1)
}

fn invalid() -> Error {
    Error::RustError("invalid encrypted authentication secret".into())
}
