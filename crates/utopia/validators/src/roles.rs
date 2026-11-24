//! Roles and permissions: `Utopia\Database\Role`, `Permission`, and the `Roles` and
//! `Permissions` validators of `utopia-php/database`, with Appwrite's limits.
//!
//! A role is `name[:identifier][/dimension]`, a permission is `type("role")`. The validators
//! are the ones Appwrite runs on the `permissions` parameter of every create and on the
//! `roles` parameter of a membership, so their messages are what clients read.

use crate::key::{MAX_UID_LENGTH, key, key_description};
use crate::text::{LABEL_DESCRIPTION, label};
use crate::{Json, Message, contains, decimal};

/// `Roles::ROLES`, in the order `Roles` reports them.
pub const ROLES: [&[u8]; 7] = [b"any", b"guests", b"users", b"user", b"team", b"member", b"label"];

/// `PermissionType` values, in the order `PermissionType::cases()` lists them.
pub const PERMISSION_TYPES: [&[u8]; 5] = [b"create", b"read", b"update", b"delete", b"write"];

/// `Roles::USER_DIMENSIONS`.
pub const USER_DIMENSIONS: [&[u8]; 2] = [b"verified", b"unverified"];

/// One part of a role, as `Roles::CONFIG` describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// Whether the part may be given.
    pub allowed: bool,
    /// Whether the part has to be given.
    pub required: bool,
    /// The values it may take, when they are fixed.
    pub options: &'static [&'static [u8]],
}

impl Part {
    const FORBIDDEN: Part = Part { allowed: false, required: false, options: &[] };
    const REQUIRED: Part = Part { allowed: true, required: true, options: &[] };
    const OPTIONAL: Part = Part { allowed: true, required: false, options: &[] };
    const VERIFIED: Part = Part { allowed: true, required: false, options: &USER_DIMENSIONS };
}

/// The rule for one role name: what its identifier and dimension may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleConfig {
    /// The identifier part.
    pub identifier: Part,
    /// The dimension part.
    pub dimension: Part,
}

/// `Roles::CONFIG`, by role name.
pub fn role_config(name: &[u8]) -> Option<RoleConfig> {
    Some(match name {
        b"any" | b"guests" => RoleConfig { identifier: Part::FORBIDDEN, dimension: Part::FORBIDDEN },
        b"users" => RoleConfig { identifier: Part::FORBIDDEN, dimension: Part::VERIFIED },
        b"user" => RoleConfig { identifier: Part::REQUIRED, dimension: Part::VERIFIED },
        b"team" => RoleConfig { identifier: Part::REQUIRED, dimension: Part::OPTIONAL },
        b"member" | b"label" => RoleConfig { identifier: Part::REQUIRED, dimension: Part::FORBIDDEN },
        _ => return None,
    })
}

/// A parsed role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Role<'a> {
    /// The role name (`user`, `team`, ...).
    pub name: &'a [u8],
    /// The identifier, `''` when absent.
    pub identifier: &'a [u8],
    /// The dimension, `''` when absent.
    pub dimension: &'a [u8],
}

/// Why `Role::parse()` throws: `Roles` reports the exception's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// `explode('/', ...)` did not give exactly two parts.
    Dimensions,
    /// The dimension part is `''`.
    EmptyDimension,
}

impl ParseError {
    /// The exception's message.
    pub fn message(self) -> &'static str {
        match self {
            ParseError::Dimensions => "Only one dimension can be provided",
            ParseError::EmptyDimension => "Dimension must not be empty",
        }
    }
}

/// `Role::parse()`, shared with `Permission::parse()`, which splits the role the same way.
///
/// PHP: `Role::parse()`.
pub fn parse_role(value: &[u8]) -> Result<Role<'_>, ParseError> {
    let mut parts = value.split(|byte| *byte == b':');
    let name = parts.next().unwrap_or_default();
    let identifier = parts.next();
    let has_dimension = value.contains(&b'/');

    match (identifier, has_dimension) {
        (None, false) => Ok(Role { name, identifier: b"", dimension: b"" }),
        (Some(identifier), false) => Ok(Role { name, identifier, dimension: b"" }),
        (None, true) => {
            let (name, dimension) = split_dimension(value)?;
            Ok(Role { name, identifier: b"", dimension })
        }
        (Some(identifier), true) => {
            let (identifier, dimension) = split_dimension(identifier)?;
            Ok(Role { name, identifier, dimension })
        }
    }
}

fn split_dimension(value: &[u8]) -> Result<(&[u8], &[u8]), ParseError> {
    let parts: Vec<&[u8]> = value.split(|byte| *byte == b'/').collect();
    let [name, dimension] = parts.as_slice() else {
        return Err(ParseError::Dimensions);
    };
    if dimension.is_empty() {
        return Err(ParseError::EmptyDimension);
    }
    Ok((name, dimension))
}

/// A parsed permission: its type and the role it grants to. The role is owned because
/// `Permission::parse()` removes every `")` from it, so it is not always a slice of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    /// The permission type (`read`, `create`, ...), as given.
    pub permission: Vec<u8>,
    role_name: Vec<u8>,
    role_identifier: Vec<u8>,
    role_dimension: Vec<u8>,
}

impl Permission {
    /// The role the permission grants to.
    pub fn role(&self) -> Role<'_> {
        Role { name: &self.role_name, identifier: &self.role_identifier, dimension: &self.role_dimension }
    }
}

/// `Permission::parse()`: the permission string as a type and a role. The error is the
/// exception's message.
///
/// PHP: `Permission::parse()`.
pub fn parse_permission(value: &[u8]) -> Result<Permission, Message> {
    let Some((permission, rest)) = split_once(value, b"(\"") else {
        let mut message = b"Invalid permission string format: \"".to_vec();
        message.extend_from_slice(value);
        message.extend_from_slice(b"\".");
        return Err(message);
    };

    // `explode('("', $permission)` must give exactly two parts.
    if split_once(rest, b"(\"").is_some() {
        let mut message = b"Invalid permission string format: \"".to_vec();
        message.extend_from_slice(value);
        message.extend_from_slice(b"\".");
        return Err(message);
    }

    if !PERMISSION_TYPES.contains(&permission) {
        let mut message = b"Invalid permission type: \"".to_vec();
        message.extend_from_slice(permission);
        message.extend_from_slice(b"\".");
        return Err(message);
    }

    // `str_replace('")', '', $permissionParts[1])`: every occurrence goes.
    let mut role_bytes = Vec::with_capacity(rest.len());
    let mut index = 0;
    while index < rest.len() {
        if rest[index..].starts_with(b"\")") {
            index += 2;
        } else {
            role_bytes.push(rest[index]);
            index += 1;
        }
    }

    let role = parse_role(&role_bytes).map_err(|error| error.message().as_bytes().to_vec())?;
    Ok(Permission {
        permission: permission.to_vec(),
        role_name: role.name.to_vec(),
        role_identifier: role.identifier.to_vec(),
        role_dimension: role.dimension.to_vec(),
    })
}

/// The `toString()` of a permission: `type("role")`.
pub fn permission_string(permission: &[u8], role: &Role<'_>) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(permission.len() + role.name.len() + role.identifier.len() + role.dimension.len() + 6);
    out.extend_from_slice(permission);
    out.extend_from_slice(b"(\"");
    out.extend_from_slice(&role_string(role));
    out.extend_from_slice(b"\")");
    out
}

/// The `toString()` of a role: `name[:identifier][/dimension]`.
pub fn role_string(role: &Role<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(role.name);
    if !role.identifier.is_empty() {
        out.push(b':');
        out.extend_from_slice(role.identifier);
    }
    if !role.dimension.is_empty() {
        out.push(b'/');
        out.extend_from_slice(role.dimension);
    }
    out
}

/// What `Roles` and `Permissions` hold: the cap and the accepted names.
#[derive(Debug, Clone, Copy)]
pub struct Rules<'a> {
    /// `$length`: the most entries accepted, `0` for no limit.
    pub length: usize,
    /// `$allowed`: the names an entry must start with.
    pub allowed: &'a [&'a [u8]],
}

/// The rules of `new Roles()`: no cap, every role.
pub const ROLES_RULES: Rules<'static> = Rules { length: 0, allowed: &ROLES };

/// The rules of `new Permissions()`: no cap, every permission type.
pub const PERMISSIONS_RULES: Rules<'static> = Rules { length: 0, allowed: &PERMISSION_TYPES };

/// `Roles::isValid()`.
pub fn roles(rules: Rules<'_>, values: &[&[u8]]) -> Result<(), Message> {
    validate(rules, values, Entry::Role)
}

/// `Roles::isValid()` on a decoded request value: the array and entry checks first, with the
/// messages a client sees when `roles` is not an array of strings.
pub fn roles_value(value: Json<'_>, rules: Rules<'_>) -> Result<(), Message> {
    entries(value, rules, Entry::Role)
}

/// `Permissions::isValid()` on a decoded request value.
pub fn permissions_value(value: Json<'_>, rules: Rules<'_>) -> Result<(), Message> {
    entries(value, rules, Entry::Permission)
}

fn entries(value: Json<'_>, rules: Rules<'_>, entry: Entry) -> Result<(), Message> {
    let items = match value {
        Json::List(items) => items.to_vec(),
        Json::Map(entries) => entries.iter().map(|(_, value)| *value).collect(),
        _ => return Err(not_array(entry)),
    };

    if rules.length != 0 && items.len() > rules.length {
        let mut message = b"You can only provide up to ".to_vec();
        decimal(rules.length as i64, &mut message);
        message.push(b' ');
        message.extend_from_slice(entry.plural());
        message.push(b'.');
        return Err(message);
    }

    let mut values = Vec::with_capacity(items.len());
    for item in &items {
        match item {
            Json::Str(value) => values.push(*value),
            _ => return Err(not_string(entry)),
        }
    }

    validate(rules, &values, entry)
}

fn not_array(entry: Entry) -> Message {
    match entry {
        Entry::Role => b"Roles must be an array of strings.".to_vec(),
        Entry::Permission => b"Permissions must be an array of strings.".to_vec(),
    }
}

fn not_string(entry: Entry) -> Message {
    match entry {
        Entry::Role => b"Every role must be of type string.".to_vec(),
        Entry::Permission => b"Every permission must be of type string.".to_vec(),
    }
}

/// `Permissions::isValid()`.
pub fn permissions(rules: Rules<'_>, values: &[&[u8]]) -> Result<(), Message> {
    validate(rules, values, Entry::Permission)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Role,
    Permission,
}

impl Entry {
    fn plural(self) -> &'static [u8] {
        match self {
            Entry::Role => b"roles",
            Entry::Permission => b"permissions",
        }
    }
}

fn validate(rules: Rules<'_>, values: &[&[u8]], entry: Entry) -> Result<(), Message> {
    if rules.length != 0 && values.len() > rules.length {
        let mut message = b"You can only provide up to ".to_vec();
        decimal(rules.length as i64, &mut message);
        message.push(b' ');
        message.extend_from_slice(entry.plural());
        message.push(b'.');
        return Err(message);
    }

    for &value in values {
        if value == b"*" {
            return Err(match entry {
                Entry::Role => b"Wildcard role \"*\" has been replaced. Use \"any\" instead.".to_vec(),
                Entry::Permission => b"Wildcard permission \"*\" has been replaced. Use \"any\" instead.".to_vec(),
            });
        }

        if contains(value, b"role:") {
            return Err(match entry {
                Entry::Role => {
                    b"Roles using the \"role:\" prefix have been removed. Use \"users\", \"guests\", or \"any\" instead."
                        .to_vec()
                }
                Entry::Permission => {
                    b"Permissions using the \"role:\" prefix have been replaced. Use \"users\", \"guests\", or \"any\" instead."
                        .to_vec()
                }
            });
        }

        if !rules.allowed.iter().any(|allowed| value.starts_with(allowed)) {
            return Err(not_allowed(entry, value, rules.allowed));
        }

        match entry {
            Entry::Role => match parse_role(value) {
                Ok(role) => valid_role(&role)?,
                Err(error) => return Err(error.message().as_bytes().to_vec()),
            },
            Entry::Permission => valid_role(&parse_permission(value)?.role())?,
        }
    }

    Ok(())
}

/// `Roles::isValid()` on the role of one entry: its name, identifier and dimension against
/// `Roles::CONFIG`.
///
/// PHP: `Roles::isValidRole()`.
pub fn valid_role(role: &Role<'_>) -> Result<(), Message> {
    let Some(config) = role_config(role.name) else {
        let mut message = b"Role \"".to_vec();
        message.extend_from_slice(role.name);
        message.extend_from_slice(b"\" is not allowed. Must be one of: ");
        join(&mut message, &ROLES);
        message.push(b'.');
        return Err(message);
    };

    check_identifier(role, config.identifier)?;
    check_dimension(role, config.dimension)
}

fn role_prefix(name: &[u8]) -> Message {
    let mut message = b"Role \"".to_vec();
    message.extend_from_slice(name);
    message.push(b'"');
    message
}

/// `Roles::isValidRole()`'s identifier block.
fn check_identifier(role: &Role<'_>, part: Part) -> Result<(), Message> {
    let value = role.identifier;

    if !part.allowed && !empty(value) {
        let mut message = role_prefix(role.name);
        message.extend_from_slice(b" can not have an ID value.");
        return Err(message);
    }

    if part.allowed && part.required && empty(value) {
        let mut message = role_prefix(role.name);
        message.extend_from_slice(b" must have an ID value.");
        return Err(message);
    }

    if part.allowed && !empty(value) {
        if role.name == b"label" {
            if !label(value) {
                let mut message = role_prefix(role.name);
                message.extend_from_slice(b" identifier value is invalid: ");
                message.extend_from_slice(LABEL_DESCRIPTION.as_bytes());
                return Err(message);
            }
        } else if !key(false, MAX_UID_LENGTH, value) {
            let mut message = role_prefix(role.name);
            message.extend_from_slice(b" identifier value is invalid: ");
            key_description(MAX_UID_LENGTH, &mut message);
            return Err(message);
        }
    }

    Ok(())
}

/// `Roles::isValidRole()`'s dimension block.
fn check_dimension(role: &Role<'_>, part: Part) -> Result<(), Message> {
    let value = role.dimension;

    if !part.allowed && !empty(value) {
        let mut message = role_prefix(role.name);
        message.extend_from_slice(b" can not have a dimension value.");
        return Err(message);
    }

    if part.allowed && part.required && empty(value) {
        let mut message = role_prefix(role.name);
        message.extend_from_slice(b" must have a dimension value.");
        return Err(message);
    }

    if part.allowed && !empty(value) {
        if !part.options.is_empty() && !part.options.contains(&value) {
            let mut message = role_prefix(role.name);
            message.extend_from_slice(b" dimension value is invalid. Must be one of: ");
            join(&mut message, part.options);
            message.push(b'.');
            return Err(message);
        }
        if !key(false, 81, value) {
            let mut message = role_prefix(role.name);
            message.extend_from_slice(b" dimension value is invalid: ");
            key_description(81, &mut message);
            return Err(message);
        }
    }

    Ok(())
}

/// `Permission::aggregate()`: a `write` permission becomes `create`, `update` and `delete`,
/// and the result keeps the first spelling of each permission.
///
/// PHP: `Permission::aggregate()`.
pub fn aggregate_permissions(values: Option<&[&[u8]]>, allowed: &[&[u8]]) -> Result<Option<Vec<Vec<u8>>>, Message> {
    let Some(values) = values else {
        return Ok(None);
    };

    let mut aggregated: Vec<Vec<u8>> = Vec::new();
    for &value in values {
        let permission = parse_permission(value)?;
        if permission.permission != b"write" {
            push_unique(&mut aggregated, permission_string(&permission.permission, &permission.role()));
            continue;
        }
        for sub in [b"create".as_slice(), b"update", b"delete"] {
            if allowed.contains(&sub) {
                push_unique(&mut aggregated, permission_string(sub, &permission.role()));
            }
        }
    }

    Ok(Some(aggregated))
}

fn push_unique(values: &mut Vec<Vec<u8>>, value: Vec<u8>) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// `Roles::isValid()` / `Permissions::isValid()` when an entry's name is not allowed.
fn not_allowed(entry: Entry, value: &[u8], allowed: &[&[u8]]) -> Message {
    let mut message = match entry {
        Entry::Role => b"Role \"".to_vec(),
        Entry::Permission => b"Permission \"".to_vec(),
    };
    message.extend_from_slice(value);
    message.extend_from_slice(b"\" is not allowed. Must be one of: ");
    join(&mut message, allowed);
    message.push(b'.');
    message
}

fn join(out: &mut Vec<u8>, values: &[&[u8]]) {
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(b", ");
        }
        out.extend_from_slice(value);
    }
}

/// PHP `empty()` of a string: `''` and `'0'`.
fn empty(value: &[u8]) -> bool {
    value.is_empty() || value == b"0"
}

/// `strpos()`/`substr()` pair: the two halves around the first occurrence.
fn split_once<'a>(value: &'a [u8], needle: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let at = value.windows(needle.len()).position(|window| window == needle)?;
    Some((&value[..at], &value[at + needle.len()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(result: Result<(), Message>) -> String {
        String::from_utf8(result.unwrap_err()).unwrap()
    }

    #[test]
    fn parses_roles() {
        assert_eq!(parse_role(b"any"), Ok(Role { name: b"any", identifier: b"", dimension: b"" }));
        assert_eq!(parse_role(b"user:abc"), Ok(Role { name: b"user", identifier: b"abc", dimension: b"" }));
        assert_eq!(parse_role(b"users/verified"), Ok(Role { name: b"users", identifier: b"", dimension: b"verified" }));
        assert_eq!(
            parse_role(b"user:abc/verified"),
            Ok(Role { name: b"user", identifier: b"abc", dimension: b"verified" })
        );
        // Extra colon parts are ignored, as `explode(':')` + `$parts[1]` does in PHP.
        assert_eq!(parse_role(b"user:a:b"), Ok(Role { name: b"user", identifier: b"a", dimension: b"" }));
        assert_eq!(parse_role(b"a/b/c"), Err(ParseError::Dimensions));
        assert_eq!(parse_role(b"a/"), Err(ParseError::EmptyDimension));
        assert_eq!(parse_role(b"a:b/"), Err(ParseError::EmptyDimension));
        assert_eq!(ParseError::Dimensions.message(), "Only one dimension can be provided");
    }

    #[test]
    fn parses_permissions() {
        assert!(parse_permission(b"read(\"any\")").is_ok());
        assert!(parse_permission(b"delete(\"user:abc/verified\")").is_ok());
        assert_eq!(
            String::from_utf8(parse_permission(b"read").unwrap_err()).unwrap(),
            "Invalid permission string format: \"read\"."
        );
        assert_eq!(
            String::from_utf8(parse_permission(b"fetch(\"any\")").unwrap_err()).unwrap(),
            "Invalid permission type: \"fetch\"."
        );
        assert_eq!(
            String::from_utf8(parse_permission(b"read(\"user:a/b/c\")").unwrap_err()).unwrap(),
            "Only one dimension can be provided"
        );
        // `explode('("', ...)` must give exactly two parts.
        assert_eq!(
            String::from_utf8(parse_permission(b"read(\"a(\"b\")").unwrap_err()).unwrap(),
            "Invalid permission string format: \"read(\"a(\"b\")\"."
        );
        let permission = parse_permission(b"read(\"team:abc/admin\")").unwrap();
        assert_eq!(permission_string(&permission.permission, &permission.role()), b"read(\"team:abc/admin\")");
    }

    #[test]
    fn role_rules() {
        assert!(roles(ROLES_RULES, &[b"any", b"guests", b"users", b"users/verified"]).is_ok());
        assert!(roles(ROLES_RULES, &[b"user:abc", b"user:abc/unverified", b"team:abc/admin"]).is_ok());
        assert!(roles(ROLES_RULES, &[b"member:abc", b"label:beta"]).is_ok());

        assert_eq!(message(roles(ROLES_RULES, &[b"*"])), "Wildcard role \"*\" has been replaced. Use \"any\" instead.");
        assert_eq!(
            message(roles(ROLES_RULES, &[b"role:guest"])),
            "Roles using the \"role:\" prefix have been removed. Use \"users\", \"guests\", or \"any\" instead."
        );
        assert_eq!(
            message(roles(ROLES_RULES, &[b"invited"])),
            "Role \"invited\" is not allowed. Must be one of: any, guests, users, user, team, member, label."
        );
        assert_eq!(message(roles(ROLES_RULES, &[b"any:abc"])), "Role \"any\" can not have an ID value.");
        assert_eq!(message(roles(ROLES_RULES, &[b"any/verified"])), "Role \"any\" can not have a dimension value.");
        assert_eq!(message(roles(ROLES_RULES, &[b"user"])), "Role \"user\" must have an ID value.");
        assert_eq!(
            message(roles(ROLES_RULES, &[b"user:_abc"])),
            "Role \"user\" identifier value is invalid: Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char"
        );
        assert_eq!(
            message(roles(ROLES_RULES, &[b"user:abc/admin"])),
            "Role \"user\" dimension value is invalid. Must be one of: verified, unverified."
        );
        assert_eq!(
            message(roles(ROLES_RULES, &[b"label:Beta"])),
            format!("Role \"label\" identifier value is invalid: {LABEL_DESCRIPTION}")
        );
        assert_eq!(
            message(roles(ROLES_RULES, &[b"member:abc/admin"])),
            "Role \"member\" can not have a dimension value."
        );
        // `empty('0')` is true, so `'0'` counts as no identifier at all.
        assert_eq!(message(roles(ROLES_RULES, &[b"user:0"])), "Role \"user\" must have an ID value.");
        assert!(roles(ROLES_RULES, &[b"any:0"]).is_ok());
        let capped = Rules { length: 2, allowed: &ROLES };
        assert_eq!(message(roles(capped, &[b"any", b"guests", b"users"])), "You can only provide up to 2 roles.");
    }

    #[test]
    fn php_empty_identifier() {
        // `Roles::isValidRole()` reads the identifier with `empty()`, and `empty('0')` is true:
        // for a role whose identifier is forbidden `'0'` is accepted as "no identifier", and
        // for a role that requires one `'0'` is refused.
        assert!(valid_role(&Role { name: b"any", identifier: b"0", dimension: b"" }).is_ok());
        assert!(valid_role(&Role { name: b"guests", identifier: b"0", dimension: b"" }).is_ok());
        assert_eq!(
            String::from_utf8(valid_role(&Role { name: b"user", identifier: b"0", dimension: b"" }).unwrap_err())
                .unwrap(),
            "Role \"user\" must have an ID value."
        );
        assert_eq!(
            String::from_utf8(valid_role(&Role { name: b"team", identifier: b"0", dimension: b"admin" }).unwrap_err())
                .unwrap(),
            "Role \"team\" must have an ID value."
        );
        // An identifier that is not empty is still held to its validator.
        assert!(valid_role(&Role { name: b"team", identifier: b"abc", dimension: b"admin" }).is_ok());
    }

    #[test]
    fn array_and_entry_checks() {
        assert_eq!(
            String::from_utf8(permissions_value(Json::Str(b"read"), PERMISSIONS_RULES).unwrap_err()).unwrap(),
            "Permissions must be an array of strings."
        );
        assert_eq!(
            String::from_utf8(permissions_value(Json::List(&[Json::Int(1)]), PERMISSIONS_RULES).unwrap_err()).unwrap(),
            "Every permission must be of type string."
        );
        assert_eq!(
            String::from_utf8(roles_value(Json::Int(1), ROLES_RULES).unwrap_err()).unwrap(),
            "Roles must be an array of strings."
        );
        assert_eq!(
            String::from_utf8(roles_value(Json::List(&[Json::Bool(true)]), ROLES_RULES).unwrap_err()).unwrap(),
            "Every role must be of type string."
        );
        assert!(permissions_value(Json::List(&[Json::Str(b"read(\"any\")")]), PERMISSIONS_RULES).is_ok());
        let capped = Rules { length: 1, allowed: &PERMISSION_TYPES };
        assert_eq!(
            String::from_utf8(
                permissions_value(Json::List(&[Json::Str(b"read(\"any\")"), Json::Int(1)]), capped).unwrap_err()
            )
            .unwrap(),
            "You can only provide up to 1 permissions."
        );
    }

    #[test]
    fn permission_rules() {
        assert!(permissions(PERMISSIONS_RULES, &[b"read(\"any\")", b"write(\"users\")"]).is_ok());
        assert_eq!(
            message(permissions(PERMISSIONS_RULES, &[b"*"])),
            "Wildcard permission \"*\" has been replaced. Use \"any\" instead."
        );
        assert_eq!(
            message(permissions(PERMISSIONS_RULES, &[b"read(\"*\")"])),
            "Role \"*\" is not allowed. Must be one of: any, guests, users, user, team, member, label."
        );
        assert_eq!(
            message(permissions(PERMISSIONS_RULES, &[b"read(\"role:guest\")"])),
            "Permissions using the \"role:\" prefix have been replaced. Use \"users\", \"guests\", or \"any\" instead."
        );
        assert_eq!(
            message(permissions(PERMISSIONS_RULES, &[b"fetch(\"any\")"])),
            "Permission \"fetch(\"any\")\" is not allowed. Must be one of: create, read, update, delete, write."
        );
        assert_eq!(
            message(permissions(PERMISSIONS_RULES, &[b"read(\"user\")"])),
            "Role \"user\" must have an ID value."
        );
        let create_and_read = Rules { length: 0, allowed: &[b"create", b"read"] };
        assert_eq!(
            message(permissions(create_and_read, &[b"update(\"any\")"])),
            "Permission \"update(\"any\")\" is not allowed. Must be one of: create, read."
        );
    }

    #[test]
    fn aggregates_permissions() {
        let values =
            aggregate_permissions(Some(&[b"write(\"any\")", b"read(\"any\")"]), &PERMISSION_TYPES).unwrap().unwrap();
        assert_eq!(
            values,
            [
                b"create(\"any\")".to_vec(),
                b"update(\"any\")".to_vec(),
                b"delete(\"any\")".to_vec(),
                b"read(\"any\")".to_vec()
            ]
        );
        let limited = aggregate_permissions(Some(&[b"write(\"any\")"]), &[b"create", b"read"]).unwrap().unwrap();
        assert_eq!(limited, [b"create(\"any\")".to_vec()]);
        assert_eq!(aggregate_permissions(None, &PERMISSION_TYPES).unwrap(), None);
        let duplicated =
            aggregate_permissions(Some(&[b"write(\"any\")", b"create(\"any\")"]), &PERMISSION_TYPES).unwrap().unwrap();
        assert_eq!(duplicated.len(), 3);
    }
}
