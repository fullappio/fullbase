//! Cleanup statements that account mutations have to run beside their own write.
//!
//! The account routes live in `account/**` and are owned by a separate change;
//! these are the exact statements they must add. Keeping the SQL in files lets
//! `session-security-proof.mjs` execute the same text the Worker embeds.
//!
//! * `account_deleted` covers privacy finding P-13. The device table has no
//!   foreign key on `active_user_id`, and the cascade that removes sessions only
//!   clears the active pointer: `client_metadata` (IP, user agent, country) and
//!   a device whose only sessions belonged to the deleted account survive the
//!   account deletion. The statements must run **before** the `platform_users`
//!   delete, while the user's sessions and active pointers still exist.
//! * `email_changed` covers privacy finding P-14. Changing the account address
//!   updates `platform_users.email` and the profile, but the imported
//!   `platform_legacy_identity_emails` row and its
//!   `platform_identity_email_owners` claim are independent rows. The
//!   statements must run **after** the address update, so the new address is
//!   already on `platform_users` and a legacy row is not released while it is
//!   still the account address.
//!
//! The existing database triggers already delete contact tokens
//! (`platform_account_tokens_contact_changed`) and pending invite secrets
//! (`platform_team_invites_invalidate`) when the profile address changes, so
//! these statements do not repeat that work.
#![allow(dead_code)] // Called by `account/**`; that surface is owned by another change.

use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

const ACCOUNT_DEVICES_DELETE: &str = include_str!("cleanup/account_devices_delete.sql");
const ACCOUNT_DEVICES_RELEASE: &str = include_str!("cleanup/account_devices_release.sql");
const EMAIL_LEGACY_DELETE: &str = include_str!("cleanup/email_legacy_delete.sql");
const EMAIL_OWNER_RELEASE: &str = include_str!("cleanup/email_owner_release.sql");
const EMAIL_CONFLICT_DELETE: &str = include_str!("cleanup/email_conflict_delete.sql");

/// Statements that strip a deleted account from account-switching devices.
///
/// Prepend the returned statements to the batch that deletes the user, before
/// `DELETE FROM platform_users`:
///
/// ```ignore
/// let mut statements = session::cleanup::account_deleted(&db, &user.project_id, &user.user_id)?;
/// statements.push(log);
/// statements.push(removed);
/// db.batch(statements).await?;
/// ```
///
/// A device whose only sessions belong to the deleted user is removed with its
/// credential. A device that still holds another user's session keeps the row,
/// but loses the active user, the active session and the `client_metadata`
/// that named the deleted user.
pub(crate) fn account_deleted(
    db: &D1Database,
    project: &str,
    user: &str,
) -> Result<Vec<D1PreparedStatement>> {
    let bindings = [D1Type::Text(project), D1Type::Text(user)];
    Ok(vec![
        db.prepare(ACCOUNT_DEVICES_DELETE).bind_refs(bindings.iter())?,
        db.prepare(ACCOUNT_DEVICES_RELEASE).bind_refs(bindings.iter())?,
    ])
}

/// Statements that release the previous address of a changed account e-mail.
///
/// Append the returned statements after the `platform_users` update that wrote
/// the new address. The helper is a no-op for an empty previous address, and
/// the caller must only use it for e-mail changes, not phone changes.
pub(crate) fn email_changed(
    db: &D1Database,
    project: &str,
    user: &str,
    previous: &str,
) -> Result<Vec<D1PreparedStatement>> {
    if previous.is_empty() {
        return Ok(Vec::new());
    }
    let bindings = [D1Type::Text(project), D1Type::Text(user), D1Type::Text(previous)];
    Ok(vec![
        db.prepare(EMAIL_LEGACY_DELETE).bind_refs(bindings.iter())?,
        db.prepare(EMAIL_OWNER_RELEASE).bind_refs(bindings.iter())?,
        db.prepare(EMAIL_CONFLICT_DELETE).bind_refs(bindings.iter())?,
    ])
}