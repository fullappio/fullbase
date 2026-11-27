use serde_json::{Map, Value, json};
use utopia_domains::Domain;
use worker::{Request, Response, Result, d1::D1Database};

use crate::{
    account::{input_named_fields, invalid_parameter},
    database_queries::pagination,
    http,
};

use super::{Project, model::passkey_origins, platforms, private_json};

pub(crate) struct Policy {
    pub id: &'static str,
    legacy: Option<&'static str>,
    fields: &'static [Field],
}

struct Field {
    name: &'static str,
    path: &'static str,
    kind: Kind,
    default: DefaultValue,
    missing: Missing,
}

enum Kind {
    Bool,
    Integer(u64, u64),
    DenyList,
    RelyingParty,
}

enum DefaultValue {
    Bool(bool),
    Integer(u64),
    EmptyText,
    EmptyList,
}

#[derive(Clone, Copy, PartialEq)]
enum Missing {
    Preserve,
    UseDefault,
    Required,
    RequiredNullable,
}

use DefaultValue::{Bool, EmptyList, EmptyText, Integer};
use Missing::{Preserve, Required, RequiredNullable, UseDefault};

const fn field(name: &'static str, path: &'static str, kind: Kind, default: DefaultValue, missing: Missing) -> Field {
    Field { name, path, kind, default, missing }
}

const fn flag(name: &'static str, path: &'static str, default: bool, missing: Missing) -> Field {
    field(name, path, Kind::Bool, Bool(default), missing)
}

const fn policy(id: &'static str, legacy: Option<&'static str>, fields: &'static [Field]) -> Policy {
    Policy { id, legacy, fields }
}

static POLICIES: &[Policy] = &[
    policy(
        "password-dictionary",
        Some("password-dictionary"),
        &[
            flag("enabled", "passwordDictionary", false, Required),
            field("denyList", "passwordDictionaryDenyList", Kind::DenyList, EmptyList, Preserve),
        ],
    ),
    policy(
        "password-history",
        Some("password-history"),
        &[field("total", "passwordHistory", Kind::Integer(1, 20), Integer(0), RequiredNullable)],
    ),
    policy(
        "password-strength",
        None,
        &[
            field("min", "passwordStrength.min", Kind::Integer(8, 256), Integer(8), Preserve),
            flag("uppercase", "passwordStrength.uppercase", false, Preserve),
            flag("lowercase", "passwordStrength.lowercase", false, Preserve),
            flag("number", "passwordStrength.number", false, Preserve),
            flag("symbols", "passwordStrength.symbols", false, Preserve),
        ],
    ),
    policy(
        "password-personal-data",
        Some("personal-data"),
        &[
            flag("enabled", "personalDataCheck", false, Required),
            field("denyList", "personalDataDenyList", Kind::DenyList, EmptyList, Preserve),
        ],
    ),
    policy(
        "password-pwned",
        None,
        &[
            flag("enabled", "passwordPwned.enabled", true, Preserve),
            flag("sessions", "passwordPwned.sessions", false, Preserve),
            flag("users", "passwordPwned.users", false, Preserve),
        ],
    ),
    policy(
        "password-rotation",
        None,
        &[
            flag("enabled", "passwordRotation.enabled", false, Preserve),
            field("maxAge", "passwordRotation.maxAge", Kind::Integer(86400, 315360000), Integer(31536000), Preserve),
        ],
    ),
    policy("session-alert", Some("session-alerts"), &[flag("enabled", "sessionAlerts", false, Required)]),
    policy(
        "session-duration",
        Some("duration"),
        &[field("duration", "duration", Kind::Integer(60, 31536000), Integer(31536000), Required)],
    ),
    policy(
        "session-invalidation",
        Some("session-invalidation"),
        &[flag("enabled", "invalidateSessions", true, Required)],
    ),
    policy(
        "session-limit",
        Some("max-sessions"),
        &[field("total", "maxSessions", Kind::Integer(1, 100), Integer(0), Required)],
    ),
    policy(
        "user-limit",
        Some("limit"),
        &[field("total", "limit", Kind::Integer(0, 10000), Integer(0), RequiredNullable)],
    ),
    policy(
        "membership-privacy",
        Some("memberships-privacy"),
        &[
            flag("userId", "membershipsUserId", false, Preserve),
            flag("userEmail", "membershipsUserEmail", false, Preserve),
            flag("userPhone", "membershipsUserPhone", false, Preserve),
            flag("userName", "membershipsUserName", false, Preserve),
            flag("userMFA", "membershipsMfa", false, Preserve),
            flag("userAccessedAt", "membershipsUserAccessedAt", false, Preserve),
        ],
    ),
    policy(
        "mfa-factors",
        None,
        &[
            flag("totp", "mfaFactors.totp", true, Preserve),
            flag("email", "mfaFactors.email", true, Preserve),
            flag("phone", "mfaFactors.phone", true, Preserve),
            flag("custom", "mfaFactors.custom", false, Preserve),
        ],
    ),
    policy("deny-aliased-email", None, &[flag("enabled", "canonicalEmails", false, UseDefault)]),
    policy("deny-disposable-email", None, &[flag("enabled", "disposableEmails", false, UseDefault)]),
    policy("deny-free-email", None, &[flag("enabled", "freeEmails", false, UseDefault)]),
    policy("deny-corporate-email", None, &[flag("enabled", "corporateEmails", false, UseDefault)]),
    policy("deny-realtime-guests", None, &[flag("enabled", "realtimeGuests", false, UseDefault)]),
    policy("passkey", None, &[field("rpId", "passkeyRpId", Kind::RelyingParty, EmptyText, UseDefault)]),
    policy("account-devices", Some("account-devices"), &[flag("enabled", "accountDevices", true, Required)]),
];

pub(super) fn get(id: &str) -> Option<&'static Policy> {
    POLICIES.iter().find(|policy| policy.id == id)
}

pub(super) fn legacy(id: &str) -> Option<&'static Policy> {
    POLICIES.iter().find(|policy| policy.legacy == Some(id))
}

pub(super) fn http_alias(path: &str) -> Option<&'static Policy> {
    let id = match path {
        "/v1/project/policies/deny-canonical-email" | "/v1/project/auth/canonical-emails" => "deny-aliased-email",
        "/v1/project/auth/disposable-emails" => "deny-disposable-email",
        "/v1/project/auth/free-emails" => "deny-free-email",
        "/v1/project/auth/corporate-emails" => "deny-corporate-email",
        _ => return None,
    };
    get(id)
}

pub(super) async fn list(request: &Request, db: &D1Database, project: &Project, auth: &Value) -> Result<Response> {
    let (offset, limit, include_total) = match pagination(request, POLICIES.len()) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let page = POLICIES.iter().skip(offset).take(limit);
    let registered = if page.clone().any(|policy| policy.id == "passkey") {
        platforms::documents(db, &project.id).await?
    } else {
        Vec::new()
    };
    let policies = page.map(|policy| policy.view(auth, &registered)).collect::<Vec<_>>();
    let total = if include_total { POLICIES.len() } else { 0 };
    private_json(&json!({ "policies": policies, "total": total }))
}

impl Policy {
    pub(super) fn view(&self, auth: &Value, registered: &[Value]) -> Value {
        let mut model = Map::from_iter(self.fields.iter().map(|field| (field.name.to_owned(), field.current(auth))));
        model.insert("$id".to_owned(), json!(self.id));
        if self.id == "passkey" {
            model.insert("origins".to_owned(), json!(passkey_origins(auth, registered)));
        }
        Value::Object(model)
    }

    pub(super) async fn changes(
        &self,
        request: &mut Request,
    ) -> Result<std::result::Result<Map<String, Value>, Response>> {
        let names = self.fields.iter().map(|field| field.name).collect::<Vec<_>>();
        let options = match input_named_fields(request, &names, 256 * 1024).await? {
            Ok(data) => data,
            Err(response) => return Ok(Err(response)),
        };
        let mut changes = Map::new();
        for field in self.fields {
            let value = match field.validate(options.get(field.name)) {
                Ok(value) => value,
                Err(message) => return Ok(Err(invalid_parameter(field.name, &message)?)),
            };
            if let Some(value) = value {
                changes.insert(field.path.to_owned(), value);
            }
        }
        Ok(Ok(changes))
    }

    pub(super) fn apply(&self, auth: &mut Value, changes: &Map<String, Value>) {
        for field in self.fields {
            let value = changes.get(field.path).cloned().or_else(|| {
                matches!(self.id, "password-strength" | "password-pwned" | "password-rotation")
                    .then(|| field.current(auth))
            });
            let Some(value) = value else { continue };
            if let Some((group, key)) = field.path.split_once('.') {
                if !auth[group].is_object() {
                    auth[group] = json!({});
                }
                auth[group][key] = value;
            } else {
                auth[field.path] = value;
            }
        }
    }
}

impl Field {
    fn current(&self, auth: &Value) -> Value {
        let value = self.path.split_once('.').map_or_else(|| &auth[self.path], |(group, key)| &auth[group][key]);
        if value.is_null() { self.default.value() } else { value.clone() }
    }

    fn validate(&self, input: Option<&Value>) -> std::result::Result<Option<Value>, String> {
        let value = match input {
            Some(value) if !value.is_null() => value,
            Some(_) if self.missing == RequiredNullable => return Ok(Some(self.default.value())),
            None if self.missing == UseDefault => return Ok(Some(self.default.value())),
            _ if self.missing == Preserve => return Ok(None),
            _ => return Err("Missing required parameter".to_owned()),
        };
        let normalized = match self.kind {
            Kind::Bool => match value {
                Value::Bool(_) => Some(value.clone()),
                Value::String(value) if value == "true" || value == "1" => Some(json!(true)),
                Value::String(value) if value == "false" || value == "0" => Some(json!(false)),
                _ => None,
            },
            Kind::Integer(min, max) => value
                .as_u64()
                .or_else(|| value.as_str()?.parse().ok())
                .filter(|number| (min..=max).contains(number))
                .map(|number| json!(number)),
            Kind::DenyList => value
                .as_array()
                .filter(|terms| {
                    terms.len() <= 100
                        && terms
                            .iter()
                            .all(|term| term.as_str().is_some_and(|name| (1..=256).contains(&name.chars().count())))
                })
                .map(|_| value.clone()),
            Kind::RelyingParty => value
                .as_str()
                .filter(|rp| {
                    rp.is_empty()
                        || *rp == "localhost"
                        || (rp.len() <= 253
                            && rp.is_ascii()
                            && Domain::new(rp.as_bytes())
                                .is_ok_and(|domain| domain.is_known() && !domain.registerable().is_empty()))
                })
                .map(|_| value.clone()),
        };
        normalized.map(Some).ok_or_else(|| match self.kind {
            Kind::Bool => "Value must be a valid boolean".to_owned(),
            // Utopia's Range validator prints its bounds through `number_format`.
            Kind::Integer(min, max) => {
                format!("Value must be a valid range between {} and {}", thousands(min), thousands(max))
            }
            Kind::DenyList => "Value must be an array of up to 100 strings with 1 to 256 characters".to_owned(),
            Kind::RelyingParty => {
                "Value must be a valid registrable domain. Use \"localhost\" for local development.".to_owned()
            }
        })
    }
}

impl DefaultValue {
    fn value(&self) -> Value {
        match self {
            Self::Bool(value) => json!(value),
            Self::Integer(value) => json!(value),
            Self::EmptyText => json!(""),
            Self::EmptyList => json!([]),
        }
    }
}

pub(super) fn invalid_policy() -> Result<Response> {
    let ids = POLICIES.iter().map(|policy| policy.id).collect::<Vec<_>>().join(", ");
    http::error(400, "general_argument_invalid", &format!("Invalid `policyId` param: Value must be one of ({ids})"))
}

/// PHP `number_format($value)`: the digits grouped by three with commas.
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
