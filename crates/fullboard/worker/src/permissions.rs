//! Roles and permissions of the reference.
//!
//! The grammar itself lives in [`grammar`], a dependency-free port of
//! `Utopia\Database\Role`/`Permission` and the `Roles`/`Permissions` validators
//! from `utopia-php/database` 10.1.4. This module adapts it to the Worker: the
//! permission-string helpers the handlers call, the JSON parameter validators,
//! ACL-role derivation for a session, and the project-key privilege flag.

mod grammar;

use crate::session::SessionUser;
use serde_json::Value;
use worker::Result;

// The handlers and the standalone grammar proof need the constants and the
// parser types; the functions are used below.
#[allow(unused_imports)]
pub use grammar::{
    DNS_LABEL_MAX_LENGTH, MAX_DIMENSION_LENGTH, MAX_PERMISSIONS, MAX_ROLES, MAX_UID_LENGTH, PERMISSION_TYPES,
    ParseError, ROLES, Role, USER_DIMENSIONS, dns_label, label as valid_label_identifier, parse_role, permits,
    validate_parts,
};
use grammar::{
    aggregate, parse_permission, validate_permission, validate_role as validate_role_message, validate_roles,
};

/// The role every caller holds, authenticated or not.
pub const ROLE_ANY: &str = "any";
/// The role of an unauthenticated caller.
pub const ROLE_GUESTS: &str = "guests";
/// The role of an authenticated caller.
pub const ROLE_USERS: &str = "users";
/// The permission actions a create endpoint accepts: the reference's default
/// `Permissions(100)` list, without `create` on a record that does not exist yet.
pub const WITH_CREATE_ACTIONS: [&str; 5] = ["create", "read", "update", "delete", "write"];
/// The permission actions an update endpoint with `Permissions(100)` accepts.
pub const WITHOUT_CREATE_ACTIONS: [&str; 4] = ["read", "update", "delete", "write"];
/// The actions a `write` grant expands to on a record ACL.
pub const RECORD_WRITE_ACTIONS: [&str; 3] = ["read", "update", "delete"];
/// The actions a `write` grant expands to on a collection/table/bucket ACL.
pub const RESOURCE_WRITE_ACTIONS: [&str; 4] = ["create", "read", "update", "delete"];

/// `type("role")`.
pub fn format(action: &str, role: &str) -> String {
    format!(r#"{action}("{role}")"#)
}

/// The permission actions [`parse`] accepts for an endpoint.
///
/// `allow_create` distinguishes the create form, which excludes `create`, from
/// the update form, which includes it. Both keep the reference's order so an
/// error reads the same as the validator's.
pub fn allowed_actions(allow_create: bool) -> &'static [&'static str] {
    if allow_create { &WITH_CREATE_ACTIONS } else { &WITHOUT_CREATE_ACTIONS }
}

/// A permission parsed into its canonical action and role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// The permission action (`read`, `write`, ...).
    pub action: String,
    /// The canonical role string (`team:abc/admin`, ...).
    pub role: String,
}

/// Parse one permission and return the exact validator message on failure.
pub fn parse_owned(value: &str, actions: &[&str]) -> std::result::Result<Parsed, String> {
    let permission = {
        validate_permission(value, actions)?;
        parse_permission(value)?
    };
    let role = grammar::role_string(&permission.role());
    Ok(Parsed { action: permission.action.to_owned(), role })
}

/// Parse one permission into borrowed action and role slices.
///
/// This is the hot-path form used by the handlers: it returns `None` whenever
/// the canonical role is not a prefix of the spelling given, so a caller can
/// never match an ACL against a role the reference would have canonicalised
/// differently. Use [`parse_owned`] when the exact message or spelling matters.
pub fn parse(value: &str, allow_create: bool) -> Option<(&str, &str)> {
    let parsed = parse_owned(value, allowed_actions(allow_create)).ok()?;
    let action_end = value.find("(\"")?;
    let raw_end = value.len().checked_sub(2)?;
    let raw = value.get(action_end + 2..raw_end)?;
    // `parse_permission` removed every `")` and `Role::parse` drops extra colon
    // parts, so the canonical role is normally a prefix of the raw role. If it is
    // not, the spelling is one of the reference's pathological forms: refuse it
    // rather than hand back a role that will not match.
    if !raw.starts_with(parsed.role.as_str()) {
        return None;
    }
    let role_end = action_end + 2 + parsed.role.len();
    Some((&value[..action_end], &value[action_end + 2..role_end]))
}

/// `Roles::isValid()` for one role.
pub(crate) fn valid_role(role: &str) -> bool {
    validate_role_message(role).is_ok()
}

/// Validate a decoded `permissions` parameter against an endpoint's actions.
///
/// The returned strings are the input values in order. The error is the exact
/// `Permissions` validator description; [`param_error`] adds the API prefix.
pub fn validate_permissions(value: &Value, actions: &[&str]) -> std::result::Result<Vec<String>, String> {
    let values = value.as_array().ok_or_else(|| "Permissions must be an array of strings.".to_owned())?;
    if values.len() > MAX_PERMISSIONS {
        return Err(format!("You can only provide up to {MAX_PERMISSIONS} permissions."));
    }
    let mut parsed = Vec::with_capacity(values.len());
    for value in values {
        parsed.push(value.as_str().ok_or_else(|| "Every permission must be of type string.".to_owned())?);
    }
    validate_permission_list(&parsed, actions, MAX_PERMISSIONS)?;
    Ok(parsed.into_iter().map(str::to_owned).collect())
}

/// Validate decoded `roles`/`execute`/`subscribe` strings against `Roles`.
///
/// A team membership role list is not this validator: the reference checks it
/// with `ArrayList(new Key(maxLength: 81), 100)`, which accepts any key.
#[allow(dead_code)] // the functions/topics handlers still validate their own role lists
pub fn validate_roles_value(value: &Value, limit: usize) -> std::result::Result<Vec<String>, String> {
    let values = value.as_array().ok_or_else(|| "Roles must be an array of strings.".to_owned())?;
    if limit != 0 && values.len() > limit {
        return Err(format!("You can only provide up to {limit} roles."));
    }
    let mut parsed = Vec::with_capacity(values.len());
    for value in values {
        parsed.push(value.as_str().ok_or_else(|| "Every role must be of type string.".to_owned())?);
    }
    validate_roles(&parsed, limit)?;
    Ok(parsed.into_iter().map(str::to_owned).collect())
}

/// Validate a list of permission strings, already decoded.
pub fn validate_permission_list(values: &[&str], actions: &[&str], limit: usize) -> std::result::Result<(), String> {
    if limit != 0 && values.len() > limit {
        return Err(format!("You can only provide up to {limit} permissions."));
    }
    values.iter().try_for_each(|value| validate_permission(value, actions))
}

/// `Permission::aggregate()` over already-validated permission strings.
///
/// `allowed` is the endpoint's aggregate list: records, files, videos and
/// presences expand `write` to update/delete; collections, tables and buckets
/// expand it to create/update/delete.
pub fn aggregate_permissions(values: &[String], allowed: &[&str]) -> std::result::Result<Vec<String>, String> {
    let values: Vec<&str> = values.iter().map(String::as_str).collect();
    aggregate(&values, allowed)
}

/// Validate and aggregate a decoded `permissions` parameter.
#[allow(dead_code)] // call sites still inline their aggregate loop
pub fn validate_and_aggregate(
    value: &Value,
    actions: &[&str],
    allowed: &[&str],
) -> std::result::Result<Vec<String>, String> {
    let values = validate_permissions(value, actions)?;
    aggregate_permissions(&values, allowed)
}

/// The reference framework's argument error for a validator description.
#[allow(dead_code)] // call sites still build their own message
pub fn param_error(field: &str, message: &str) -> String {
    format!("Invalid `{field}` param: {message}")
}

/// A project key is the reference's server credential.
///
/// `app/controllers/shared/api.php` calls `Authorization::setStatus(false)` for a
/// standard, ephemeral or dynamic key on its own project, so the data plane
/// skips ACL checks entirely. Such a key is not `guests`: [`caller_roles`] only
/// has a session to look at and returns the guest roles for `None`, which is
/// correct for an unauthenticated request but under-grants a key. Handlers that
/// destructure [`crate::access::Access::Granted`] must keep `key_digest` and
/// consult this flag (or [`credential_roles`]) instead of using the guest roles.
pub fn privileged(key_digest: Option<&str>) -> bool {
    key_digest.is_some()
}

/// The message of the 401 a REST write answers when the caller grants a role it does not hold.
///
/// The reference prints `Authorization::getRoles()` in insertion order: `app/http.php` adds
/// `any`, `app/controllers/shared/api.php` then adds the request role (`users` for a signed-in
/// user) before the user's own roles, so `users` precedes `user:<id>`. [`caller_roles`] keeps
/// the `User::getRoles()` order the other surfaces use; only this message moves `users`.
pub fn ungranted_roles_message(roles: &[String]) -> String {
    let users = roles.iter().any(|role| role == ROLE_USERS);
    let mut ordered: Vec<&str> = Vec::with_capacity(roles.len());
    for role in roles {
        if users && role == ROLE_USERS {
            continue;
        }
        ordered.push(role);
        if users && role == ROLE_ANY {
            ordered.push(ROLE_USERS);
        }
    }
    format!("Permissions must be one of: ({})", ordered.join(", "))
}

/// `Document::getPermissionsByType()`: the roles a stored permission list grants
/// one action, in their stored order.
pub fn roles_for_action(permissions: &Value, action: &str) -> Vec<String> {
    permissions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|permission| {
            let (kind, rest) = permission.split_once("(\"")?;
            (kind == action).then(|| rest.strip_suffix("\")").unwrap_or(rest).to_owned())
        })
        .collect()
}

/// The description `Utopia\Database\Validator\Authorization::isValid()` leaves
/// when the caller holds none of `permissions` for `action`. The reference
/// registers `users` right after `any`, before the user's own roles, and
/// `json_encode` escapes `/` and non-ASCII characters.
pub fn authorization_message(action: &str, roles: &[String], permissions: &[String]) -> String {
    let Some(last) = permissions.last() else {
        return format!("No permissions provided for action '{action}'");
    };
    let users = roles.iter().any(|role| role == ROLE_USERS);
    let mut ordered: Vec<&str> = Vec::with_capacity(roles.len());
    for role in roles {
        if users && role == ROLE_USERS {
            continue;
        }
        ordered.push(role);
        if users && role == ROLE_ANY {
            ordered.push(ROLE_USERS);
        }
    }
    format!(
        "Missing \"{action}\" permission for role \"{last}\". Only \"{}\" scopes are allowed and \"{}\" was given.",
        php_json_list(&ordered),
        php_json_list(permissions),
    )
}

/// `json_encode()` of a list of strings with PHP's default flags.
fn php_json_list<S: AsRef<str>>(values: &[S]) -> String {
    let mut out = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('"');
        for unit in value.as_ref().chars() {
            match unit {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '/' => out.push_str("\\/"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || !c.is_ascii() => {
                    let mut buffer = [0u16; 2];
                    for code in c.encode_utf16(&mut buffer) {
                        out.push_str(&format!("\\u{code:04x}"));
                    }
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
    out.push(']');
    out
}

/// The ACL roles of a credential, or `None` when it is a privileged project key
/// whose ACL checks the reference skips.
#[allow(dead_code)] // callers read `Access::Granted.key_digest` themselves today
pub fn credential_roles(session: Option<&SessionUser>, key_digest: Option<&str>) -> Result<Option<Vec<String>>> {
    if privileged(key_digest) {
        return Ok(None);
    }
    caller_roles(session).map(Some)
}

/// The roles an actor holds, in the reference's order:
/// `any`, then the user's own roles, then the confirmed membership roles, then
/// the account labels. A guest only has `any` and `guests`.
///
/// A standard project key reaches this function as `None` and therefore looks
/// like a guest; use [`credential_roles`] or [`privileged`] for a key.
pub fn caller_roles(session: Option<&SessionUser>) -> Result<Vec<String>> {
    let mut roles = vec![ROLE_ANY.to_owned()];
    if let Some(user) = session {
        let profile: Value = serde_json::from_str(&user.account_profile)?;
        // An organization key is a server credential: it gets the team roles
        // and `any`, but none of the user/verification/label roles the
        // reference omits for a key actor.
        if profile["$organizationKey"] == true {
            roles.extend(serde_json::from_str::<Vec<String>>(&user.membership_roles)?);
            return Ok(roles);
        }
        let verified = ["emailVerification", "phoneVerification"]
            .iter()
            .any(|field| profile.get(field).and_then(Value::as_bool) == Some(true));
        let dimension = if verified { "verified" } else { "unverified" };
        let individual = format!("user:{}", user.user_id);
        roles.extend([
            individual.clone(),
            ROLE_USERS.to_owned(),
            format!("{individual}/{dimension}"),
            format!("{ROLE_USERS}/{dimension}"),
        ]);
        roles.extend(serde_json::from_str::<Vec<String>>(&user.membership_roles)?);
        if let Some(labels) = profile.get("labels").and_then(Value::as_array) {
            roles.extend(labels.iter().filter_map(Value::as_str).map(|label| format!("label:{label}")));
        }
    } else {
        roles.push(ROLE_GUESTS.to_owned());
    }
    Ok(roles)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    // Messages captured from the frozen reference (storage-acl A/B run).
    #[test]
    fn authorization_message_matches_the_reference_for_a_guest() {
        let message = authorization_message("read", &owned(&["any", "guests"]), &owned(&["users"]));
        assert_eq!(
            message,
            r#"Missing "read" permission for role "users". Only "["any","guests"]" scopes are allowed and "["users"]" was given."#
        );
    }

    #[test]
    fn authorization_message_puts_users_after_any_and_escapes_slashes() {
        let roles = owned(&[
            "any",
            "user:storage-bob",
            "users",
            "user:storage-bob/verified",
            "users/verified",
            "team:storage-team-two",
            "member:storage-bob-membership",
            "team:storage-team-two/member",
        ]);
        let message = authorization_message("read", &roles, &owned(&["user:storage-alice"]));
        assert_eq!(
            message,
            r#"Missing "read" permission for role "user:storage-alice". Only "["any","users","user:storage-bob","user:storage-bob\/verified","users\/verified","team:storage-team-two","member:storage-bob-membership","team:storage-team-two\/member"]" scopes are allowed and "["user:storage-alice"]" was given."#
        );
    }

    #[test]
    fn authorization_message_without_permissions_names_the_action() {
        assert_eq!(
            authorization_message("update", &owned(&["any"]), &[]),
            "No permissions provided for action 'update'"
        );
    }

    #[test]
    fn roles_for_action_keeps_the_stored_order() {
        let stored = serde_json::json!(["read(\"user:a\")", "update(\"user:a\")", "read(\"team:t/owner\")"]);
        assert_eq!(roles_for_action(&stored, "read"), ["user:a", "team:t/owner"]);
        assert!(roles_for_action(&stored, "delete").is_empty());
    }

    fn session(profile: Value, membership_roles: &[&str]) -> SessionUser {
        SessionUser {
            project_id: "project".to_owned(),
            user_id: "user".to_owned(),
            session_id: "session".to_owned(),
            digest: "digest".to_owned(),
            enabled: 1,
            password_reset_required: 0,
            minimum_factors: 1,
            factors: 1,
            prefs: "{}".to_owned(),
            membership_roles: serde_json::json!(membership_roles).to_string(),
            account_profile: profile.to_string(),
            jwt_expires_at_ms: None,
            impersonated_by: None,
        }
    }

    #[test]
    fn guests_only_hold_any_and_guests() {
        assert_eq!(caller_roles(None).unwrap(), ["any", "guests"]);
    }

    #[test]
    fn a_verified_user_holds_its_own_roles_memberships_and_labels() {
        let user = session(
            serde_json::json!({"emailVerification": true, "phoneVerification": false, "labels": ["admin"]}),
            &["team:team", "member:membership", "team:team/editor"],
        );
        assert_eq!(
            caller_roles(Some(&user)).unwrap(),
            [
                "any",
                "user:user",
                "users",
                "user:user/verified",
                "users/verified",
                "team:team",
                "member:membership",
                "team:team/editor",
                "label:admin",
            ]
        );
    }

    #[test]
    fn the_ungranted_roles_message_lists_the_request_role_before_the_user_roles() {
        let user = session(serde_json::json!({"emailVerification": true, "labels": ["admin"]}), &["team:team"]);
        assert_eq!(
            ungranted_roles_message(&caller_roles(Some(&user)).unwrap()),
            "Permissions must be one of: (any, users, user:user, user:user/verified, users/verified, team:team, \
             label:admin)"
        );
        assert_eq!(ungranted_roles_message(&caller_roles(None).unwrap()), "Permissions must be one of: (any, guests)");
    }

    #[test]
    fn an_unverified_user_holds_the_unverified_dimension() {
        let user = session(serde_json::json!({"emailVerification": false, "phoneVerification": false}), &[]);
        assert_eq!(
            caller_roles(Some(&user)).unwrap(),
            ["any", "user:user", "users", "user:user/unverified", "users/unverified"]
        );
    }

    #[test]
    fn an_organization_key_holds_only_any_and_its_team_roles() {
        let user = session(
            serde_json::json!({"$organizationKey": true, "labels": ["admin"], "emailVerification": true}),
            &["team:org", "team:org/owner"],
        );
        assert_eq!(caller_roles(Some(&user)).unwrap(), ["any", "team:org", "team:org/owner"]);
    }

    #[test]
    fn a_project_key_is_privileged_not_a_guest() {
        assert!(privileged(Some("digest")));
        assert!(!privileged(None));
        assert_eq!(credential_roles(None, Some("digest")).unwrap(), None);
        assert_eq!(credential_roles(None, None).unwrap(), Some(vec!["any".to_owned(), "guests".to_owned()]));
    }

    #[test]
    fn parses_the_permission_strings_the_handlers_accept() {
        assert_eq!(parse(r#"read("any")"#, false), Some(("read", "any")));
        assert_eq!(parse(r#"write("team:abc/admin")"#, true), Some(("write", "team:abc/admin")));
        // A record create endpoint excludes create.
        assert_eq!(parse(r#"create("users")"#, false), None);
        assert_eq!(parse(r#"create("users")"#, true), Some(("create", "users")));
        // Extra colon parts are canonicalised away.
        assert_eq!(parse(r#"read("user:a:b")"#, false), Some(("read", "user:a")));
        assert_eq!(parse(r#"read("users:0/verified")"#, false), None);
        assert_eq!(parse(r#"read("*")"#, false), None);
        assert_eq!(parse(r#"*"#, false), None);
    }

    #[test]
    fn validates_and_aggregates_a_permissions_array() {
        let value =
            serde_json::json!([r#"read("users")"#, r#"write("users")"#, r#"read("users")"#, r#"update("users")"#]);
        assert_eq!(
            validate_and_aggregate(&value, &WITHOUT_CREATE_ACTIONS, &RECORD_WRITE_ACTIONS).unwrap(),
            [r#"read("users")"#, r#"update("users")"#, r#"delete("users")"#]
        );
        assert_eq!(
            validate_and_aggregate(&value, &WITH_CREATE_ACTIONS, &RESOURCE_WRITE_ACTIONS).unwrap(),
            [r#"read("users")"#, r#"create("users")"#, r#"update("users")"#, r#"delete("users")"#]
        );
        let too_many = Value::Array((0..=MAX_PERMISSIONS).map(|_| Value::from(r#"read("any")"#)).collect());
        assert_eq!(
            validate_permissions(&too_many, &WITHOUT_CREATE_ACTIONS).unwrap_err(),
            "You can only provide up to 100 permissions."
        );
    }

    #[test]
    fn surfaces_the_exact_validator_description() {
        let value = serde_json::json!([r#"read("label:my-label")"#]);
        assert_eq!(
            param_error("permissions", &validate_permissions(&value, &WITHOUT_CREATE_ACTIONS).unwrap_err()),
            format!(
                "Invalid `permissions` param: Role \"label\" identifier value is invalid: {}",
                grammar::label_description()
            )
        );
    }
}
