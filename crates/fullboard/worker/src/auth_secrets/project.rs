//! Secrets carried inside `platform_projects.project_metadata`.
//!
//! SMTP and LDAP bind passwords used to be stored in clear next to the rest of
//! the project settings (P-06). They are now sealed like every other credential,
//! but they live in a sibling field so the clear slot stays empty and a
//! plaintext scan of the row is unambiguous:
//!
//! ```text
//! "smtp": {"sealedPassword": "{\"version\":1,\"nonce\":\"…\",\"data\":\"…\"}"}
//! "ldap": {"sealedBindPassword": "…"}
//! ```
//!
//! The associated data is `[project, "", "project-metadata", "<field>"]`, so a
//! value cannot be moved between projects, between the two fields, or reused for
//! another resource. `crates/fullboard/migration/src/project_secrets.rs` writes
//! the same envelopes when it backfills existing rows; both sides must agree on
//! the slot names and the associated data above.
//!
//! The API model keeps masking both fields (`smtpPassword`/`ldapBindPassword`
//! are `""` in `project::model`). Nothing here changes that: a caller that needs
//! the value uses [`open_password`], which also reads a row that still holds a
//! legacy clear value, so a deployment can rotate before the backfill runs.

#![allow(dead_code)] // the SMTP/LDAP writers and readers adopt this API next; see the report.

use serde_json::{Map, Value};
use worker::{Env, Error, Result};

use super::{SEALED_UNAVAILABLE, envelope};

/// Purpose shared by every project-metadata secret.
pub(crate) const PURPOSE: &str = "project-metadata";

/// One secret field: the clear slot it replaces and the sealed slot it uses.
pub(crate) struct Field {
    /// Associated-data name, also the name reported by the migration.
    pub(crate) name: &'static str,
    /// Metadata section that owns the field.
    section: &'static str,
    /// Clear slot written before the backfill.
    clear: &'static str,
    /// Sealed slot written from now on.
    sealed: &'static str,
}

pub(crate) const SMTP_PASSWORD: Field =
    Field { name: "smtp.password", section: "smtp", clear: "password", sealed: "sealedPassword" };

pub(crate) const LDAP_BIND_PASSWORD: Field =
    Field { name: "ldap.bindPassword", section: "ldap", clear: "bindPassword", sealed: "sealedBindPassword" };

pub(crate) const FIELDS: [Field; 2] = [SMTP_PASSWORD, LDAP_BIND_PASSWORD];

/// What a metadata document currently holds for one field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    /// Not configured: absent, `null` or an empty string.
    Absent,
    /// A pre-backfill clear value. Readable, must be sealed.
    Legacy,
    /// A sealed envelope; `open_password` authenticates it.
    Sealed,
    /// The import placeholder: configured but unusable until rotated.
    Unavailable,
    /// A value that is neither an envelope nor the placeholder.
    Corrupt,
}

impl Field {
    pub(crate) fn state(&self, metadata: &Value) -> State {
        let Some(section) = metadata.get(self.section).and_then(Value::as_object) else {
            return State::Absent;
        };
        match section.get(self.sealed) {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) if value.is_empty() => {}
            Some(Value::String(value)) if envelope::is_unavailable(value) => return State::Unavailable,
            Some(Value::String(value)) if envelope::is_sealed(value) => return State::Sealed,
            Some(_) => return State::Corrupt,
        }
        match section.get(self.clear) {
            None | Some(Value::Null) => State::Absent,
            Some(Value::String(value)) if value.is_empty() => State::Absent,
            Some(Value::String(value)) if envelope::is_unavailable(value) => State::Unavailable,
            Some(Value::String(_)) => State::Legacy,
            Some(_) => State::Corrupt,
        }
    }

    /// Whether the field is configured, whether or not the value can be used.
    pub(crate) fn configured(&self, metadata: &Value) -> bool {
        !matches!(self.state(metadata), State::Absent)
    }

    fn clear_value<'a>(&self, metadata: &'a Value) -> Option<&'a str> {
        metadata.get(self.section)?.get(self.clear)?.as_str()
    }

    fn sealed_value<'a>(&self, metadata: &'a Value) -> Option<&'a str> {
        metadata.get(self.section)?.get(self.sealed)?.as_str().filter(|value| !value.is_empty())
    }
}

pub(crate) fn seal(env: &Env, project: &str, field: &Field, value: &str) -> Result<String> {
    super::seal(env, project, "", PURPOSE, field.name, value)
}

pub(crate) fn open(env: &Env, project: &str, field: &Field, sealed: &str) -> Result<String> {
    super::open(env, project, "", PURPOSE, field.name, sealed)
}

/// Seal every clear password in a metadata document, in place.
///
/// Returns how many clear secrets were sealed. Missing, `null` and empty slots
/// are removed rather than sealed, so a project that never set a password does
/// not gain an envelope. A value that is already the placeholder is moved to the
/// sealed slot unchanged. Re-running on sealed metadata changes nothing.
pub(crate) fn seal_metadata(env: &Env, project: &str, metadata: &mut Map<String, Value>) -> Result<usize> {
    let mut sealed = 0;
    for field in &FIELDS {
        let Some(section) = metadata.get_mut(field.section) else { continue };
        let Some(section) = section.as_object_mut() else { continue };
        let clear = match section.get(field.clear) {
            None | Some(Value::Null) => {
                section.remove(field.clear);
                continue;
            }
            Some(Value::String(value)) => value.clone(),
            Some(_) => return Err(Error::RustError(format!("{} is not a string", field.name))),
        };
        section.remove(field.clear);
        if clear.is_empty() {
            continue;
        }
        if envelope::is_unavailable(&clear) {
            section.insert(field.sealed.to_owned(), Value::String(SEALED_UNAVAILABLE.to_owned()));
            continue;
        }
        section.insert(field.sealed.to_owned(), Value::String(seal(env, project, field, &clear)?));
        sealed += 1;
    }
    Ok(sealed)
}

/// The usable password for a field, or `None` when it is not configured.
///
/// A sealed slot wins over a legacy clear slot. A key version that is not
/// configured, a tampered envelope and the import placeholder are errors: a
/// caller must never fall back to sending mail or binding anonymously.
pub(crate) fn open_password(env: &Env, project: &str, metadata: &Value, field: &Field) -> Result<Option<String>> {
    match field.state(metadata) {
        State::Absent => Ok(None),
        State::Unavailable => {
            Err(Error::RustError(format!("{} is sealed:unavailable and must be rotated before use", field.name)))
        }
        State::Corrupt => Err(Error::RustError(format!("{} is neither sealed nor clear", field.name))),
        State::Sealed => {
            let sealed = field
                .sealed_value(metadata)
                .ok_or_else(|| Error::RustError(format!("{} is sealed but missing its envelope", field.name)))?;
            Ok(Some(open(env, project, field, sealed)?))
        }
        State::Legacy => Ok(field.clear_value(metadata).map(str::to_owned)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{FIELDS, LDAP_BIND_PASSWORD, SMTP_PASSWORD, State};

    #[test]
    fn field_names_and_slots_are_stable() {
        assert_eq!(SMTP_PASSWORD.name, "smtp.password");
        assert_eq!(LDAP_BIND_PASSWORD.name, "ldap.bindPassword");
        assert_eq!(FIELDS.len(), 2);
        assert_ne!(SMTP_PASSWORD.name, LDAP_BIND_PASSWORD.name);
    }

    #[test]
    fn an_absent_field_stays_absent() {
        assert_eq!(SMTP_PASSWORD.state(&json!({})), State::Absent);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {}})), State::Absent);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"password": ""}})), State::Absent);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"password": null}})), State::Absent);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": []})), State::Absent);
    }

    #[test]
    fn clear_and_sealed_slots_are_distinguished() {
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"password": "clear"}})), State::Legacy);
        // The sealed slot holds the envelope as a JSON string, as `seal()` and
        // the backfill in `migration/src/project_secrets.rs` write it.
        let sealed = json!({"version": 1, "nonce": "AAAAAAAAAAAAAAAA", "data": "AAAA"}).to_string();
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"sealedPassword": sealed}})), State::Sealed);
        let object = json!({"version": 1, "nonce": "AAAAAAAAAAAAAAAA", "data": "AAAA"});
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"sealedPassword": object}})), State::Corrupt);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"sealedPassword": "sealed:unavailable"}})), State::Unavailable);
        assert_eq!(SMTP_PASSWORD.state(&json!({"smtp": {"sealedPassword": "garbage"}})), State::Corrupt);
        assert_eq!(LDAP_BIND_PASSWORD.state(&json!({"ldap": {"bindPassword": "clear"}})), State::Legacy);
        assert_eq!(LDAP_BIND_PASSWORD.state(&json!({"smtp": {"password": "clear"}})), State::Absent);
    }

    #[test]
    fn a_sealed_slot_wins_over_a_clear_slot() {
        let sealed = json!({"version": 1, "nonce": "AAAAAAAAAAAAAAAA", "data": "AAAA"}).to_string();
        assert_eq!(
            SMTP_PASSWORD.state(&json!({"smtp": {"password": "clear", "sealedPassword": sealed}})),
            State::Sealed
        );
    }
}
