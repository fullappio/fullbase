//! The reference's role and permission grammar.
//!
//! Ports `Utopia\Database\Role::parse()`, `Permission::parse()`,
//! `Validator\Roles::isValid()` / `isValidRole()`, `Validator\Permissions::isValid()`
//! and `Permission::aggregate()` from `utopia-php/database` 10.1.4, the version
//! pinned in `composer.lock`. The messages are the validator descriptions clients
//! read, so they are reproduced verbatim.
//!
//! This module uses `std` only: `permissions-proof.mjs` compiles it on its own and
//! checks the matrix without a Worker bundle or a D1 database.

/// `Roles::ROLES`, in the order `Roles` prints them.
pub const ROLES: [&str; 7] = ["any", "guests", "users", "user", "team", "member", "label"];

/// `PermissionType` values, in `PermissionType::cases()` order.
pub const PERMISSION_TYPES: [&str; 5] = ["create", "read", "update", "delete", "write"];

/// `Roles::USER_DIMENSIONS`.
pub const USER_DIMENSIONS: [&str; 2] = ["verified", "unverified"];

/// `Database::MAX_UID_DEFAULT_LENGTH`: ids, keys and the `label:` identifier.
pub const MAX_UID_LENGTH: usize = 36;

/// `Label::MAX_LENGTH` of `Utopia\Validator\Label`, the DNS-label validator.
///
/// This is *not* the cap on a `label:` role identifier: the reference validates
/// that identifier with `Utopia\Database\Validator\Label`, which extends `Key` and
/// therefore caps at [`MAX_UID_LENGTH`]. Only messaging's subscribe-role override
/// uses this DNS rule.
pub const DNS_LABEL_MAX_LENGTH: usize = 63;

/// The dimension cap: `Key(maxLength: 81)` for `project-<projectId>-<role>`.
pub const MAX_DIMENSION_LENGTH: usize = 81;

/// `APP_LIMIT_ARRAY_PARAMS_SIZE`: the most permissions a record may carry.
pub const MAX_PERMISSIONS: usize = 100;

/// `APP_LIMIT_ARRAY_PARAMS_SIZE`: the most roles a role list may carry.
pub const MAX_ROLES: usize = 100;

/// A parsed role: `name[:identifier][/dimension]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role<'a> {
    /// The role name (`user`, `team`, ...).
    pub name: &'a str,
    /// The identifier, `''` when absent.
    pub identifier: &'a str,
    /// The dimension, `''` when absent.
    pub dimension: &'a str,
}

/// Why `Role::parse()` fails: the validator reports the exception's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// `explode('/', ...)` did not give exactly two parts.
    Dimensions,
    /// The dimension part is `''`.
    EmptyDimension,
}

impl ParseError {
    /// The exception's message, which `Roles` reports verbatim.
    pub fn message(self) -> &'static str {
        match self {
            Self::Dimensions => "Only one dimension can be provided",
            Self::EmptyDimension => "Dimension must not be empty",
        }
    }
}

/// `Role::parse()`, also used for the role part of a permission.
///
/// PHP takes the second `explode(':')` part as the identifier and ignores later
/// ones; an identifier and a dimension are split on the first identifier part.
pub fn parse_role(value: &str) -> Result<Role<'_>, ParseError> {
    let parts: Vec<&str> = value.split(':').collect();
    let name = parts[0];
    let identifier = parts.get(1).copied();

    match (identifier, value.contains('/')) {
        (None, false) => Ok(Role { name, identifier: "", dimension: "" }),
        (Some(identifier), false) => Ok(Role { name, identifier, dimension: "" }),
        (None, true) => {
            let (name, dimension) = split_dimension(value)?;
            Ok(Role { name, identifier: "", dimension })
        }
        (Some(identifier), true) => {
            let (identifier, dimension) = split_dimension(identifier)?;
            Ok(Role { name, identifier, dimension })
        }
    }
}

fn split_dimension(value: &str) -> Result<(&str, &str), ParseError> {
    let parts: Vec<&str> = value.split('/').collect();
    let [name, dimension] = parts.as_slice() else {
        return Err(ParseError::Dimensions);
    };
    if dimension.is_empty() {
        return Err(ParseError::EmptyDimension);
    }
    Ok((name, dimension))
}

/// A parsed permission: its type and the role it grants to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission<'a> {
    /// The permission type (`read`, `create`, ...), as given.
    pub action: &'a str,
    /// The role parts, owned because `Permission::parse()` removes every `")`
    /// from the role, so it is not always a slice of the input.
    pub role_name: String,
    /// The role identifier.
    pub role_identifier: String,
    /// The role dimension.
    pub role_dimension: String,
}

impl Permission<'_> {
    /// The role the permission grants to.
    pub fn role(&self) -> Role<'_> {
        Role { name: &self.role_name, identifier: &self.role_identifier, dimension: &self.role_dimension }
    }
}

/// `Permission::parse()`: the permission string as a type and a role.
///
/// The error is the message `Permissions` reports for the malformed value.
pub fn parse_permission(value: &str) -> Result<Permission<'_>, String> {
    let parts: Vec<&str> = value.split("(\"").collect();
    let [action, rest] = parts.as_slice() else {
        return Err(format!("Invalid permission string format: \"{value}\"."));
    };

    if !PERMISSION_TYPES.contains(action) {
        return Err(format!("Invalid permission type: \"{action}\"."));
    }

    // `str_replace('")', '', ...)`: every occurrence goes.
    let role_text = rest.replace("\")", "");
    let role = parse_role(&role_text).map_err(|error| error.message().to_owned())?;
    Ok(Permission {
        action,
        role_name: role.name.to_owned(),
        role_identifier: role.identifier.to_owned(),
        role_dimension: role.dimension.to_owned(),
    })
}

/// The `toString()` of a role: `name[:identifier][/dimension]`.
///
/// PHP tests the parts with `if ($this->identifier)`, so `''` and `'0'` are
/// omitted, exactly like [`php_empty`].
pub fn role_string(role: &Role<'_>) -> String {
    let mut value = role.name.to_owned();
    if !php_empty(role.identifier) {
        value.push(':');
        value.push_str(role.identifier);
    }
    if !php_empty(role.dimension) {
        value.push('/');
        value.push_str(role.dimension);
    }
    value
}

/// The `toString()` of a permission: `type("role")`.
pub fn permission_string(action: &str, role: &Role<'_>) -> String {
    format!("{action}(\"{}\")", role_string(role))
}

/// `Roles::isValid()` for one role.
pub fn validate_role(value: &str) -> Result<(), String> {
    if value == "*" {
        return Err("Wildcard role \"*\" has been replaced. Use \"any\" instead.".to_owned());
    }
    if value.contains("role:") {
        return Err(
            "Roles using the \"role:\" prefix have been removed. Use \"users\", \"guests\", or \"any\" instead."
                .to_owned(),
        );
    }
    if !ROLES.iter().any(|allowed| value.starts_with(allowed)) {
        return Err(not_allowed("Role", value, &ROLES));
    }

    let role = parse_role(value).map_err(|error| error.message().to_owned())?;
    validate_parts(role)
}

/// `Roles::isValid()` over a list: the count, then every entry.
pub fn validate_roles(values: &[&str], limit: usize) -> Result<(), String> {
    if limit != 0 && values.len() > limit {
        return Err(format!("You can only provide up to {limit} roles."));
    }
    values.iter().try_for_each(|value| validate_role(value))
}

/// `Roles::isValidRole()`: the identifier and dimension rules of one parsed role.
pub fn validate_parts(role: Role<'_>) -> Result<(), String> {
    let Some(config) = config(role.name) else {
        return Err(format!("Role \"{}\" is not allowed. Must be one of: {}.", role.name, ROLES.join(", ")));
    };

    if !config.identifier_allowed && !php_empty(role.identifier) {
        return Err(format!("Role \"{}\" can not have an ID value.", role.name));
    }
    if config.identifier_allowed && config.identifier_required && php_empty(role.identifier) {
        return Err(format!("Role \"{}\" must have an ID value.", role.name));
    }
    if config.identifier_allowed && !php_empty(role.identifier) {
        let (valid, description) = if role.name == "label" {
            (label(role.identifier), label_description())
        } else {
            (key(role.identifier, MAX_UID_LENGTH), key_description(MAX_UID_LENGTH))
        };
        if !valid {
            return Err(format!("Role \"{}\" identifier value is invalid: {description}", role.name));
        }
    }

    if !config.dimension_allowed && !php_empty(role.dimension) {
        return Err(format!("Role \"{}\" can not have a dimension value.", role.name));
    }
    if config.dimension_allowed && config.dimension_required && php_empty(role.dimension) {
        return Err(format!("Role \"{}\" must have a dimension value.", role.name));
    }
    if config.dimension_allowed && !php_empty(role.dimension) {
        if let Some(options) = config.dimension_options
            && !options.contains(&role.dimension)
        {
            return Err(format!(
                "Role \"{}\" dimension value is invalid. Must be one of: {}.",
                role.name,
                options.join(", ")
            ));
        }
        if !key(role.dimension, MAX_DIMENSION_LENGTH) {
            return Err(format!(
                "Role \"{}\" dimension value is invalid: {}",
                role.name,
                key_description(MAX_DIMENSION_LENGTH)
            ));
        }
    }

    Ok(())
}

/// `Permissions::isValid()` for one permission.
///
/// `allowed` is the endpoint's `PermissionType` list, in the order it is printed
/// in the error. The allowed check is a prefix test, like the reference.
pub fn validate_permission(value: &str, allowed: &[&str]) -> Result<(), String> {
    if value == "*" {
        return Err("Wildcard permission \"*\" has been replaced. Use \"any\" instead.".to_owned());
    }
    if value.contains("role:") {
        return Err(
            "Permissions using the \"role:\" prefix have been replaced. Use \"users\", \"guests\", or \"any\" instead."
                .to_owned(),
        );
    }
    if !allowed.iter().any(|action| value.starts_with(action)) {
        return Err(not_allowed("Permission", value, allowed));
    }

    validate_parts(parse_permission(value)?.role())
}

/// `Permissions::isValid()` over a list: the count, then every entry.
pub fn validate_permissions(values: &[&str], allowed: &[&str], limit: usize) -> Result<(), String> {
    if limit != 0 && values.len() > limit {
        return Err(format!("You can only provide up to {limit} permissions."));
    }
    values.iter().try_for_each(|value| validate_permission(value, allowed))
}

/// `Permission::aggregate()`: a `write` permission becomes `create`, `update` and
/// `delete` (whichever `allowed` contains), every permission is canonicalised,
/// and the result keeps the first spelling of each permission in input order.
pub fn aggregate(values: &[&str], allowed: &[&str]) -> Result<Vec<String>, String> {
    let mut aggregated = Vec::new();
    for value in values {
        let permission = parse_permission(value)?;
        if permission.action != "write" {
            push_unique(&mut aggregated, permission_string(permission.action, &permission.role()));
            continue;
        }
        for action in ["create", "update", "delete"] {
            if allowed.contains(&action) {
                push_unique(&mut aggregated, permission_string(action, &permission.role()));
            }
        }
    }
    Ok(aggregated)
}

/// Whether a stored record ACL grants `action` to one of `roles`.
///
/// `privileged` is the project-key case: the reference disables authorization for
/// a standard key, so it reads and writes every record whatever the ACL says. A
/// `write` permission grants the record's `update` and `delete`, matching
/// `Permission::aggregate()`'s record list; it never grants `read`.
pub fn permits(values: &[&str], roles: &[&str], action: &str, privileged: bool) -> bool {
    if privileged {
        return true;
    }
    values.iter().filter_map(|value| parse_permission(value).ok()).any(|permission| {
        let granted =
            permission.action == action || (permission.action == "write" && matches!(action, "update" | "delete"));
        granted && roles.iter().any(|role| *role == role_string(&permission.role()))
    })
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// `Key::getDescription()` for `max_length`.
pub fn key_description(max_length: usize) -> String {
    format!(
        "Parameter must contain at most {max_length} chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char"
    )
}

/// `Label::getDescription()`: the identifier cap is [`MAX_UID_LENGTH`].
pub fn label_description() -> String {
    format!("Value must be a valid string between 1 and {MAX_UID_LENGTH} chars containing only alphanumeric chars")
}

/// `Key::isValid()`: 1 to `max_length` characters of `A-Z a-z 0-9 . - _`,
/// not starting with `.`, `-` or `_`. Internal `$` keys are not allowed here.
pub fn key(value: &str, max_length: usize) -> bool {
    if value.is_empty() {
        return false;
    }
    let bytes = value.as_bytes();
    if matches!(bytes[0], b'_' | b'.' | b'-' | b'$') {
        return false;
    }
    bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && value.chars().count() <= max_length
}

/// `Utopia\Database\Validator\Label::isValid()`: a [`key`] that is alphanumeric
/// only, so `label:my-label` names nobody and is refused. The cap is
/// [`MAX_UID_LENGTH`] (36).
pub fn label(value: &str) -> bool {
    key(value, MAX_UID_LENGTH) && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// `Utopia\Validator\Label::isValid()`: one DNS label, 1 to 63 lowercase letters,
/// digits and hyphens, not starting or ending with a hyphen.
///
/// This is the rule messaging's subscribe-role override borrows; it is not the
/// rule for a `label:` role.
pub fn dns_label(value: &str) -> bool {
    if value.is_empty() || value.len() > DNS_LABEL_MAX_LENGTH || value.starts_with('-') || value.ends_with('-') {
        return false;
    }
    let rest: Vec<u8> = value.bytes().filter(|byte| *byte != b'-').collect();
    !rest.is_empty()
        && rest.iter().all(u8::is_ascii_alphanumeric)
        && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

#[derive(Debug, Clone, Copy)]
struct Config {
    identifier_allowed: bool,
    identifier_required: bool,
    dimension_allowed: bool,
    dimension_required: bool,
    dimension_options: Option<&'static [&'static str]>,
}

const FORBIDDEN: Config = Config {
    identifier_allowed: false,
    identifier_required: false,
    dimension_allowed: false,
    dimension_required: false,
    dimension_options: None,
};

fn config(name: &str) -> Option<Config> {
    Some(match name {
        "any" | "guests" => FORBIDDEN,
        "users" => Config {
            identifier_allowed: false,
            identifier_required: false,
            dimension_allowed: true,
            dimension_required: false,
            dimension_options: Some(&USER_DIMENSIONS),
        },
        "user" => Config {
            identifier_allowed: true,
            identifier_required: true,
            dimension_allowed: true,
            dimension_required: false,
            dimension_options: Some(&USER_DIMENSIONS),
        },
        "team" => Config {
            identifier_allowed: true,
            identifier_required: true,
            dimension_allowed: true,
            dimension_required: false,
            dimension_options: None,
        },
        "member" | "label" => Config {
            identifier_allowed: true,
            identifier_required: true,
            dimension_allowed: false,
            dimension_required: false,
            dimension_options: None,
        },
        _ => return None,
    })
}

/// `empty()` of a PHP string: `''` and `'0'`.
fn php_empty(value: &str) -> bool {
    value.is_empty() || value == "0"
}

fn not_allowed(kind: &str, value: &str, allowed: &[&str]) -> String {
    format!("{kind} \"{value}\" is not allowed. Must be one of: {}.", allowed.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(result: Result<(), String>) -> String {
        result.unwrap_err()
    }

    #[test]
    fn parses_roles_like_the_reference() {
        assert_eq!(parse_role("any"), Ok(Role { name: "any", identifier: "", dimension: "" }));
        assert_eq!(parse_role("user:abc"), Ok(Role { name: "user", identifier: "abc", dimension: "" }));
        assert_eq!(parse_role("users/verified"), Ok(Role { name: "users", identifier: "", dimension: "verified" }));
        assert_eq!(
            parse_role("user:abc/verified"),
            Ok(Role { name: "user", identifier: "abc", dimension: "verified" })
        );
        // `explode(':')` keeps only the second part: `user:a:b` is `user:a`.
        assert_eq!(parse_role("user:a:b"), Ok(Role { name: "user", identifier: "a", dimension: "" }));
        assert_eq!(parse_role("a/b/c"), Err(ParseError::Dimensions));
        assert_eq!(parse_role("a/"), Err(ParseError::EmptyDimension));
        assert_eq!(parse_role("a:b/"), Err(ParseError::EmptyDimension));
        // A colon after the dimension makes the identifier part contain the slash.
        assert_eq!(parse_role("a/b:c"), Err(ParseError::Dimensions));
    }

    #[test]
    fn parses_permissions_like_the_reference() {
        assert_eq!(parse_permission("read(\"any\")").unwrap().action, "read");
        assert!(parse_permission("delete(\"user:abc/verified\")").is_ok());
        assert_eq!(parse_permission("read").unwrap_err(), "Invalid permission string format: \"read\".");
        assert_eq!(parse_permission("fetch(\"any\")").unwrap_err(), "Invalid permission type: \"fetch\".");
        assert_eq!(parse_permission("read(\"user:a/b/c\")").unwrap_err(), "Only one dimension can be provided");
        assert_eq!(
            parse_permission("read(\"a(\"b\")").unwrap_err(),
            "Invalid permission string format: \"read(\"a(\"b\")\"."
        );
        // Every `")` is removed from the role.
        assert_eq!(parse_permission("read(\"any\")x\")").unwrap().role().name, "anyx");
    }

    #[test]
    fn accepts_the_built_in_roles() {
        for role in ["any", "guests", "users", "users/verified", "users/unverified"] {
            assert!(validate_role(role).is_ok(), "{role}");
        }
        for role in [
            "user:abc",
            "user:abc/verified",
            "user:abc/unverified",
            "team:abc",
            "team:abc/admin",
            "member:abc",
            "label:beta",
            "label:Beta123",
            // `empty('0')` counts `'0'` as no identifier at all.
            "any:0",
            "any/0",
            "team:abc/0",
            // More than one colon: the reference keeps the second part.
            "user:a:b",
            "users:0/verified",
        ] {
            assert!(validate_role(role).is_ok(), "{role}");
        }
    }

    #[test]
    fn rejects_the_reference_roles_with_their_exact_messages() {
        assert_eq!(message(validate_role("*")), "Wildcard role \"*\" has been replaced. Use \"any\" instead.");
        assert_eq!(
            message(validate_role("role:guest")),
            "Roles using the \"role:\" prefix have been removed. Use \"users\", \"guests\", or \"any\" instead."
        );
        assert_eq!(
            message(validate_role("invited")),
            "Role \"invited\" is not allowed. Must be one of: any, guests, users, user, team, member, label."
        );
        assert_eq!(message(validate_role("any:abc")), "Role \"any\" can not have an ID value.");
        assert_eq!(message(validate_role("any/verified")), "Role \"any\" can not have a dimension value.");
        assert_eq!(message(validate_role("user")), "Role \"user\" must have an ID value.");
        assert_eq!(message(validate_role("user:0")), "Role \"user\" must have an ID value.");
        assert_eq!(
            message(validate_role("user:_abc")),
            format!("Role \"user\" identifier value is invalid: {}", key_description(MAX_UID_LENGTH))
        );
        assert_eq!(
            message(validate_role("user:abc/admin")),
            "Role \"user\" dimension value is invalid. Must be one of: verified, unverified."
        );
        assert_eq!(
            message(validate_role("team:abc/a b")),
            format!("Role \"team\" dimension value is invalid: {}", key_description(MAX_DIMENSION_LENGTH))
        );
        assert_eq!(
            message(validate_role("label:my-label")),
            format!("Role \"label\" identifier value is invalid: {}", label_description())
        );
        assert_eq!(message(validate_role("label:")), "Role \"label\" must have an ID value.");
        assert_eq!(message(validate_role("member:abc/admin")), "Role \"member\" can not have a dimension value.");
        // The allowed-name check runs before the parser, so a name outside ROLES
        // never reaches `Role::parse`.
        assert_eq!(
            message(validate_role("a/b/c")),
            "Role \"a/b/c\" is not allowed. Must be one of: any, guests, users, user, team, member, label."
        );
        assert_eq!(message(validate_role("user:a/b/c")), "Only one dimension can be provided");
        assert_eq!(message(validate_role("user:a/")), "Dimension must not be empty");
    }

    #[test]
    fn enforces_the_role_lengths() {
        // The `label:` identifier is a Database\Validator\Label: 36 alphanumerics.
        let label36 = format!("label:{}", "a".repeat(MAX_UID_LENGTH));
        let label37 = format!("label:{}", "a".repeat(MAX_UID_LENGTH + 1));
        assert!(validate_role(&label36).is_ok());
        assert_eq!(
            message(validate_role(&label37)),
            format!("Role \"label\" identifier value is invalid: {}", label_description())
        );

        // The DNS Label is 63 lowercase alphanumerics/hyphens; it is not the role cap.
        assert!(dns_label(&"a".repeat(DNS_LABEL_MAX_LENGTH)));
        assert!(!dns_label(&"a".repeat(DNS_LABEL_MAX_LENGTH + 1)));
        assert!(dns_label("my-label"));
        assert!(!dns_label("my-label-"));

        // A role dimension is a Key(81), and an identifier a Key(36).
        let team81 = format!("team:abc/{}", "d".repeat(MAX_DIMENSION_LENGTH));
        let team82 = format!("team:abc/{}", "d".repeat(MAX_DIMENSION_LENGTH + 1));
        assert!(validate_role(&team81).is_ok());
        assert_eq!(
            message(validate_role(&team82)),
            format!("Role \"team\" dimension value is invalid: {}", key_description(MAX_DIMENSION_LENGTH))
        );
        assert!(validate_role(&format!("user:{}", "u".repeat(MAX_UID_LENGTH))).is_ok());
        assert!(!validate_role(&format!("user:{}", "u".repeat(MAX_UID_LENGTH + 1))).is_ok());
    }

    #[test]
    fn validates_permission_lists() {
        assert!(validate_permission("read(\"any\")", &PERMISSION_TYPES).is_ok());
        assert!(validate_permission("write(\"users\")", &PERMISSION_TYPES).is_ok());
        assert_eq!(
            message(validate_permission("*", &PERMISSION_TYPES)),
            "Wildcard permission \"*\" has been replaced. Use \"any\" instead."
        );
        assert_eq!(
            message(validate_permission("read(\"*\")", &PERMISSION_TYPES)),
            "Role \"*\" is not allowed. Must be one of: any, guests, users, user, team, member, label."
        );
        assert_eq!(
            message(validate_permission("read(\"role:guest\")", &PERMISSION_TYPES)),
            "Permissions using the \"role:\" prefix have been replaced. Use \"users\", \"guests\", or \"any\" instead."
        );
        assert_eq!(
            message(validate_permission("fetch(\"any\")", &PERMISSION_TYPES)),
            "Permission \"fetch(\"any\")\" is not allowed. Must be one of: create, read, update, delete, write."
        );
        assert_eq!(
            message(validate_permission("read(\"user\")", &PERMISSION_TYPES)),
            "Role \"user\" must have an ID value."
        );
        assert_eq!(
            message(validate_permission("update(\"any\")", &["create", "read"])),
            "Permission \"update(\"any\")\" is not allowed. Must be one of: create, read."
        );
        assert_eq!(
            message(validate_permissions(&["read(\"any\")"; MAX_PERMISSIONS + 1], &PERMISSION_TYPES, MAX_PERMISSIONS)),
            "You can only provide up to 100 permissions."
        );
        assert_eq!(
            message(validate_roles(&["any"; MAX_ROLES + 1], MAX_ROLES)),
            "You can only provide up to 100 roles."
        );
    }

    #[test]
    fn aggregates_in_input_order_and_dedupes() {
        let values = ["write(\"any\")", "read(\"any\")", "read(\"any\")", "update(\"users\")"];
        assert_eq!(
            aggregate(&values, &["create", "read", "update", "delete"]).unwrap(),
            [
                "create(\"any\")".to_owned(),
                "update(\"any\")".to_owned(),
                "delete(\"any\")".to_owned(),
                "read(\"any\")".to_owned(),
                "update(\"users\")".to_owned(),
            ]
        );
        // Documents create/update: `write` never becomes `create`.
        assert_eq!(
            aggregate(&["write(\"any\")"], &["read", "update", "delete"]).unwrap(),
            ["update(\"any\")".to_owned(), "delete(\"any\")".to_owned()]
        );
        assert!(aggregate(&["write(\"any\")"], &["read"]).unwrap().is_empty());
        // The role is canonicalised the way `Role::toString()` prints it.
        assert_eq!(aggregate(&["read(\"user:a:b\")"], &["read"]).unwrap(), ["read(\"user:a\")".to_owned()]);
        assert_eq!(
            aggregate(&["read(\"users:0/verified\")"], &["read"]).unwrap(),
            ["read(\"users/verified\")".to_owned()]
        );
    }

    #[test]
    fn evaluates_the_record_acl_matrix() {
        let guest: &[&str] = &["any", "guests"];
        let verified: &[&str] =
            &["any", "user:perm-verified", "users", "user:perm-verified/verified", "users/verified", "label:admin"];
        let member: &[&str] = &[
            "any",
            "user:perm-member",
            "users",
            "user:perm-member/verified",
            "users/verified",
            "team:perm-team",
            "member:perm-membership",
            "team:perm-team/editor",
        ];
        let cases = [
            ("read(\"any\")", guest, true),
            ("read(\"guests\")", guest, true),
            ("read(\"users\")", guest, false),
            ("read(\"users\")", verified, true),
            ("read(\"users/verified\")", verified, true),
            ("read(\"users/unverified\")", verified, false),
            ("read(\"user:perm-verified\")", verified, true),
            ("read(\"label:admin\")", verified, true),
            ("read(\"team:perm-team\")", verified, false),
            ("read(\"team:perm-team\")", member, true),
            ("read(\"team:perm-team/editor\")", member, true),
            ("read(\"member:perm-membership\")", member, true),
            ("read(\"user:nobody\")", guest, false),
        ];
        for (permission, roles, expected) in cases {
            assert_eq!(permits(&[permission], roles, "read", false), expected, "{permission} for {roles:?}");
        }
        // A `write` grant is update/delete, never read.
        assert!(!permits(&["write(\"users\")"], &verified, "read", false));
        assert!(permits(&["write(\"users\")"], &verified, "update", false));
        assert!(permits(&["write(\"users\")"], &verified, "delete", false));
        // A project key is privileged: the ACL is skipped.
        assert!(permits(&["read(\"user:nobody\")"], &guest, "read", true));
        assert!(permits(&[], &guest, "read", true));
    }
}
