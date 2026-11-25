//! Versioned envelope encryption for every credential stored at rest.
//!
//! One format covers project keys, provider credentials, transfer secrets,
//! webhook secrets, SMTP/LDAP passwords, VCS installation tokens and the
//! account material (identity, passkey, TOTP, email token) sealed by the
//! worker: an AES-256-GCM ciphertext with a fresh 96-bit nonce, bound to the
//! record it belongs to by associated data:
//!
//! ```text
//! {"version":<n>,"nonce":"<base64>","data":"<base64>"}
//! ```
//!
//! The associated data is `["<project>","<user>","<purpose>","<record>"]`
//! serialized as JSON. `purpose` names the resource kind, `record` the field or
//! row, so a value sealed for one project, purpose or record cannot be moved to
//! another: `auth_secrets::open` refuses it. A stored value that names version
//! `0`, is truncated, is tampered with, or is larger than [`MAX_SEALED_LEN`] is
//! refused instead of being parsed.
//!
//! The instance key is `_APP_OPENSSL_KEY_V{version}`; new values use
//! `_APP_OPENSSL_KEY_CURRENT` (1 when unset). Rotation is additive: keep the old
//! version configured while rows still name it, add the new version, move
//! `_APP_OPENSSL_KEY_CURRENT`, and let `reseal` rewrite rows at read time. A
//! missing, empty or shipped-placeholder key fails closed; nothing is ever
//! stored in clear as a fallback.
//!
//! `sealed:unavailable` is the documented placeholder for a credential that an
//! import could not carry. It is not an envelope: `open` refuses it with its own
//! message so a caller can tell "rotate this" from "corrupt or foreign value".
//!
//! Project metadata (SMTP `password`, LDAP `bindPassword`) keeps its sealed
//! value in a sibling field; see [`project`].

mod envelope;
pub(crate) mod project;

use worker::{Env, Result};

pub(crate) use envelope::SEALED_UNAVAILABLE;

pub fn seal(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    envelope::seal(env, project, user, purpose, record, value)
}

pub fn open(env: &Env, project: &str, user: &str, purpose: &str, record: &str, value: &str) -> Result<String> {
    envelope::open(env, project, user, purpose, record, value)
}

/// Move a stored value to `_APP_OPENSSL_KEY_CURRENT`.
///
/// `None` means it already uses the current version. A caller can reseal a row
/// as it reads it, so rotation does not need a table-wide rewrite.
pub fn reseal(
    env: &Env,
    project: &str,
    user: &str,
    purpose: &str,
    record: &str,
    value: &str,
) -> Result<Option<String>> {
    envelope::reseal(env, project, user, purpose, record, value)
}

pub(crate) fn instance_key(env: &Env, version: u32) -> Result<String> {
    envelope::instance_key(env, version)
}
