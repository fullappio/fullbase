//! The envelope itself: parsing, key selection and rotation.

use utopia_auth::secrets::{Sealed, associated_data};
use worker::{Env, Error, Result};

/// A sealed authentication secret is a few hundred bytes; anything larger is a
/// corrupt or hostile row, and decrypting it would only allocate for nothing.
pub(crate) const MAX_SEALED_LEN: usize = 16 * 1024;

/// The documented placeholder for a credential an import could not carry.
/// It is not an envelope and never opens.
pub(crate) const SEALED_UNAVAILABLE: &str = "sealed:unavailable";

/// Keys shipped in `.env` examples that must never protect stored data.
const PLACEHOLDERS: &[&str] = &["your-secret-key"];

pub(crate) fn seal(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    let version = current_version(env);
    let context = associated_data(project, user, purpose, record);
    let sealed = Sealed::seal(version, &instance_key(env, version)?, &context, value.as_bytes())
        .ok_or_else(|| Error::RustError("could not encrypt authentication secret".into()))?;
    Ok(serde_json::to_string(&sealed)?)
}

pub(crate) fn open(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    if is_unavailable(value) {
        return Err(Error::RustError(
            "authentication secret is sealed:unavailable and must be rotated before use".into(),
        ));
    }
    let sealed = parse(value)?;
    let context = associated_data(project, user, purpose, record);
    let value = sealed.open(&instance_key(env, sealed.version)?, &context).ok_or_else(invalid)?;
    std::str::from_utf8(&value).map(str::to_owned).map_err(|_| invalid())
}

/// Move a stored value to the current key version.
///
/// `None` means the value already uses the current version. The plaintext is
/// decrypted and re-encrypted in place, so a caller can rotate rows while it
/// reads them without exposing the secret to the caller.
pub(crate) fn reseal(
    env: &Env,
    project: &str,
    user: &str,
    purpose: &str,
    record: &str,
    value: &str,
) -> Result<Option<String>> {
    if is_unavailable(value) {
        return Err(Error::RustError(
            "authentication secret is sealed:unavailable and must be rotated before use".into(),
        ));
    }
    let sealed = parse(value)?;
    let current = current_version(env);
    if sealed.version == current {
        return Ok(None);
    }
    if sealed.version > current {
        return Err(Error::RustError(format!(
            "authentication secret uses key version {} but _APP_OPENSSL_KEY_CURRENT is {current}",
            sealed.version
        )));
    }
    let context = associated_data(project, user, purpose, record);
    let value = sealed.open(&instance_key(env, sealed.version)?, &context).ok_or_else(invalid)?;
    let resealed = Sealed::seal(current, &instance_key(env, current)?, &context, &value)
        .ok_or_else(|| Error::RustError("could not re-encrypt authentication secret".into()))?;
    Ok(Some(serde_json::to_string(&resealed)?))
}

/// Whether a value is a structurally valid envelope. It says nothing about the
/// instance key: `open` is what authenticates it.
pub(crate) fn is_sealed(value: &str) -> bool {
    parse(value).is_ok()
}

pub(crate) fn is_unavailable(value: &str) -> bool {
    value.trim() == SEALED_UNAVAILABLE
}

pub(crate) fn instance_key(env: &Env, version: u32) -> Result<String> {
    if version == 0 {
        return Err(invalid());
    }
    env.secret(&format!("_APP_OPENSSL_KEY_V{version}"))
        .ok()
        .map(|key| key.to_string())
        .filter(|key| !key.trim().is_empty() && !PLACEHOLDERS.contains(&key.as_str()))
        .ok_or_else(|| {
            Error::RustError(format!("authentication encryption key _APP_OPENSSL_KEY_V{version} is unavailable"))
        })
}

pub(crate) fn current_version(env: &Env) -> u32 {
    env.var("_APP_OPENSSL_KEY_CURRENT")
        .ok()
        .and_then(|value| value.to_string().parse().ok())
        .filter(|version| *version > 0)
        .unwrap_or(1)
}

fn parse(value: &str) -> Result<Sealed> {
    if value.len() > MAX_SEALED_LEN {
        return Err(invalid());
    }
    let sealed: Sealed = serde_json::from_str(value).map_err(|_| invalid())?;
    // Versions start at 1; a sealed value that names version 0 was not written
    // by this platform and must not select an unexpected instance key.
    if sealed.version == 0 {
        return Err(invalid());
    }
    Ok(sealed)
}

fn invalid() -> Error {
    Error::RustError("invalid encrypted authentication secret".into())
}

#[cfg(test)]
mod tests {
    use utopia_auth::secrets::{Sealed, associated_data};

    use super::{SEALED_UNAVAILABLE, is_sealed, is_unavailable};

    #[test]
    fn the_unavailable_placeholder_is_not_an_envelope() {
        assert!(is_unavailable(SEALED_UNAVAILABLE));
        assert!(is_unavailable("  sealed:unavailable  "));
        assert!(!is_unavailable("sealed:unavailable2"));
        assert!(!is_sealed(SEALED_UNAVAILABLE));
        assert!(!is_sealed(""));
        assert!(!is_sealed("plain text"));
    }

    #[test]
    fn sealed_values_are_structurally_recognised() {
        let context = associated_data("project", "", "project-metadata", "smtp.password");
        let sealed = Sealed::seal(1, "instance-key", &context, b"password").expect("seal");
        let encoded = serde_json::to_string(&sealed).expect("serialize");
        assert!(is_sealed(&encoded));
        assert!(!is_sealed(&encoded[..encoded.len() - 1]));
        assert_eq!(sealed.open("instance-key", &context).expect("open").as_slice(), b"password");
    }

    #[test]
    fn a_sealed_value_is_bound_to_its_project_and_field() {
        let context = associated_data("project", "", "project-metadata", "smtp.password");
        let sealed = Sealed::seal(1, "instance-key", &context, b"password").expect("seal");
        assert!(
            sealed.open("instance-key", &associated_data("other", "", "project-metadata", "smtp.password")).is_none()
        );
        assert!(
            sealed
                .open("instance-key", &associated_data("project", "", "project-metadata", "ldap.bindPassword"))
                .is_none()
        );
        assert!(
            sealed.open("instance-key", &associated_data("project", "", "project-transfer", "smtp.password")).is_none()
        );
        assert!(sealed.open("other-key", &context).is_none());
    }
}
