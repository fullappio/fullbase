use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use worker::{Env, Request, Response, Result, d1::D1Database};

use super::{Grant, Project, keys, platforms, private_json};
use crate::compat;

pub(super) const AUTH_METHODS: &[(&str, &str, bool)] = &[
    ("email-password", "emailPassword", true),
    ("magic-url", "usersAuthMagicURL", true),
    ("email-otp", "emailOtp", true),
    ("anonymous", "anonymous", true),
    ("invites", "invites", true),
    ("jwt", "JWT", true),
    ("phone", "phone", true),
    ("passkey", "passkey", false),
    ("ldap", "LDAP", false),
];

// Order follows the published Project model.
pub(super) const OPTIONAL_SERVICES: &[&str] = &[
    "account",
    "avatars",
    "databases",
    "tablesdb",
    "locale",
    "health",
    "project",
    "storage",
    "teams",
    "users",
    "vcs",
    "sites",
    "functions",
    "proxy",
    "graphql",
    "migrations",
    "messaging",
    "advisor",
];

pub(super) const PROTOCOLS: &[&str] = &["rest", "graphql", "websocket"];

#[derive(Clone, Copy, Default)]
pub(super) struct Format {
    version: Option<(u32, u32, u32)>,
    selection: compat::Selection,
}

impl Format {
    pub(super) fn read(request: &Request, env: &Env) -> Result<Self> {
        let header = request.headers().get("x-appwrite-response-format")?;
        let default = env.var("_APP_SYSTEM_RESPONSE_FORMAT").ok().map(|value| value.to_string());
        Ok(Self::negotiate(header.as_deref(), default.as_deref()))
    }

    /// Reads a header and fallback exactly as [`compat::Plan::negotiate`] does, and keeps the
    /// legacy `(major, minor, patch)` tuple the project model's older branches compare.
    pub(super) fn negotiate(header: Option<&str>, default: Option<&str>) -> Self {
        let plan = compat::Plan::negotiate(header, default, crate::http::API_VERSION);
        Self { version: plan.version.map(compat::Version::components), selection: plan.selection() }
    }

    pub(super) fn before(self, bound: (u32, u32, u32)) -> bool {
        self.version.is_some_and(|version| version < bound)
    }

    /// The response and request filters this format selects.
    pub(super) fn selection(self) -> compat::Selection {
        self.selection
    }

    pub(super) fn shape(self, output: &mut Value) {
        if let Some(methods) = output["authMethods"].as_array_mut() {
            methods.retain(|method| match method["$id"].as_str() {
                Some("ldap") => !self.before((2, 8, 0)),
                Some("passkey") => !self.before((2, 4, 0)),
                _ => true,
            });
        }
        if self.before((2, 3, 0)) && !self.before((1, 7, 0)) {
            output["devKeys"] = json!([]);
        }
    }
}

impl Project {
    pub(super) async fn response(
        &self,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        auth: &Value,
        format: Format,
    ) -> Result<Response> {
        let mut output = self.view(auth)?;
        format.shape(&mut output);
        if format.before((1, 9, 5)) {
            let metadata = serde_json::from_str(&self.project_metadata)?;
            legacy_project(output.as_object_mut().expect("project model is an object"), auth, &metadata, format);
            output["keys"] = json!(keys::legacy_profiles(env, db, grant).await?);
            output["platforms"] = json!(
                platforms::documents(db, &self.id)
                    .await?
                    .iter()
                    .map(|doc| legacy_platform(doc, format))
                    .collect::<Vec<_>>()
            );
        }
        private_json(&output)
    }

    pub fn view(&self, auth: &Value) -> worker::Result<Value> {
        let metadata: Value = serde_json::from_str(&self.project_metadata)?;
        let services: Value = serde_json::from_str(&self.services)?;
        let smtp = &metadata["smtp"];
        let ldap = &metadata["ldap"];
        let mut output = json!({
            "$id": self.id, "name": self.display_name.as_deref().unwrap_or_default(),
            "$createdAt": text(&metadata["$createdAt"]),
            "$updatedAt": text(&metadata["$updatedAt"]),
            "teamId": text(&metadata["teamId"]), "region": metadata["region"].as_str().unwrap_or("default"),
            "smtpEnabled": smtp["enabled"].as_bool().unwrap_or(false),
            "smtpSenderName": text(&smtp["senderName"]),
            "smtpSenderEmail": text(&smtp["senderEmail"]),
            "smtpReplyToName": text(&smtp["replyToName"]),
            "smtpReplyToEmail": smtp["replyToEmail"].as_str().unwrap_or_else(|| text(&smtp["replyTo"])),
            "smtpHost": text(&smtp["host"]), "smtpPort": number(&smtp["port"]).unwrap_or_default(),
            "smtpUsername": text(&smtp["username"]), "smtpPassword": "", "smtpSecure": text(&smtp["secure"]),
            "ldapEnabled": auth["LDAP"].as_bool().unwrap_or(false),
            "ldapHosts": ldap["hosts"].as_array().cloned().unwrap_or_default(),
            "ldapPort": number(&ldap["port"]).filter(|port| *port != 0)
                 .unwrap_or_else(|| if ldap["encryption"].as_str().is_some_and(|v| v != "ldaps") { 389 } else { 636 }),
            "ldapEncryption": ldap["encryption"].as_str().unwrap_or("ldaps"),
            "ldapVerification": ldap["verification"].as_bool().unwrap_or(true),
            "ldapCertificate": text(&ldap["certificate"]),
            "ldapTimeout": number(&ldap["timeout"]).filter(|timeout| *timeout != 0).unwrap_or(10),
            "ldapBaseDn": text(&ldap["baseDn"]), "ldapBindDn": text(&ldap["bindDn"]), "ldapBindPassword": "",
            "ldapUserFilter": ldap["userFilter"].as_str().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("(uid={username})"),
            "ldapRequiredGroupDn": text(&ldap["requiredGroupDn"]),
            "ldapIdAttribute": ldap["idAttribute"].as_str().unwrap_or("entryUUID"),
            "ldapEmailAttribute": ldap["emailAttribute"].as_str().unwrap_or("mail"),
            "ldapNameAttribute": ldap["nameAttribute"].as_str().unwrap_or("cn"),
            "ldapPhoneAttribute": text(&ldap["phoneAttribute"]),
            "pingCount": number(&metadata["pingCount"]).unwrap_or_default(), "pingedAt": text(&metadata["pingedAt"]),
            "labels": metadata["labels"].as_array().cloned().unwrap_or_default(),
            "prefs": object(&metadata["prefs"]), "status": metadata["status"].as_str().unwrap_or("active"),
            "onboarding": object(&metadata["onboarding"]), "blocks": metadata["blocks"].as_array().cloned().unwrap_or_default(),
            "consoleAccessedAt": text(&metadata["accessedAt"]), "wafEnabled": metadata["wafEnabled"].as_bool().unwrap_or(false),
        });
        output["authMethods"] = json!(
            AUTH_METHODS
                .iter()
                .map(|(id, key, default)| json!({"$id": id, "enabled": auth[*key].as_bool().unwrap_or(*default)}))
                .collect::<Vec<_>>()
        );
        output["services"] = json!(
            OPTIONAL_SERVICES
                .iter()
                .map(|id| {
                    let enabled = match *id {
                        "account" => self.account_enabled == 1,
                        "locale" => self.locale_enabled == 1,
                        _ => services[*id].as_bool().unwrap_or(true),
                    };
                    json!({"$id": id, "enabled": enabled})
                })
                .collect::<Vec<_>>()
        );
        output["protocols"] = json!([
            {"$id": "rest", "enabled": self.rest_enabled == 1},
            {"$id": "graphql", "enabled": self.graphql_enabled == 1},
            {"$id": "websocket", "enabled": metadata["websocketEnabled"].as_bool().unwrap_or(true)},
        ]);
        Ok(output)
    }
}

pub(super) fn passkey_origins(auth: &Value, platforms: &[Value]) -> Vec<String> {
    if let Some(origins) = auth["passkeyOrigins"].as_array().filter(|values| !values.is_empty()) {
        return origins.iter().filter_map(Value::as_str).map(str::to_owned).collect();
    }
    let rp = text(&auth["passkeyRpId"]);
    let mut origins = Vec::new();
    if !rp.is_empty() && rp != "localhost" {
        for platform in platforms {
            match self::platforms::canonical(&text(&platform["type"]).to_ascii_lowercase()) {
                "apple" => origins.push(format!("https://{rp}")),
                "android" => {
                    for fingerprint in platform["fingerprints"].as_array().into_iter().flatten() {
                        if let Some(data) = decode_fingerprint(text(fingerprint)) {
                            origins.push(format!("android:apk-key-hash:{}", URL_SAFE_NO_PAD.encode(data)));
                        }
                    }
                }
                _ => (),
            }
        }
    }
    let mut localhost = false;
    for platform in platforms {
        if self::platforms::canonical(&text(&platform["type"]).to_ascii_lowercase()) != "web" {
            continue;
        }
        let hostname = text(&platform["hostname"]).to_ascii_lowercase();
        localhost |= hostname == "localhost";
        let domain = hostname.strip_prefix("*.").unwrap_or(&hostname);
        if rp != "localhost"
            && !rp.is_empty()
            && !domain.contains('*')
            && (domain == rp || domain.strip_suffix(rp).is_some_and(|prefix| prefix.ends_with('.')))
        {
            origins.push(format!("https://{hostname}"));
        }
    }
    if localhost {
        origins.extend(["http://localhost".to_owned(), "https://localhost".to_owned()]);
    }
    let mut seen = std::collections::BTreeSet::new();
    origins.retain(|origin| seen.insert(origin.clone()));
    origins
}

pub(super) fn legacy_project(output: &mut Map<String, Value>, auth: &Value, metadata: &Value, format: Format) {
    for (group, prefix) in
        [("authMethods", "auth"), ("services", "serviceStatusFor"), ("protocols", "protocolStatusFor")]
    {
        let Some(Value::Array(flags)) = output.remove(group) else { continue };
        if group == "protocols" && format.before((1, 9, 1)) {
            continue;
        }
        for flag in flags {
            let id = text(&flag["$id"]);
            let key = if group == "authMethods" {
                AUTH_METHODS.iter().find_map(|(name, key, _)| (*name == id).then_some(*key)).unwrap_or(id)
            } else {
                id
            };
            output.insert(format!("{prefix}{}", ucfirst(key)), flag["enabled"].clone());
        }
    }
    for (key, default) in [
        ("limit", json!(0)),
        ("duration", json!(31_536_000)),
        ("maxSessions", json!(0)),
        ("passwordHistory", json!(0)),
        ("passwordDictionary", json!(false)),
        ("personalDataCheck", json!(false)),
        ("disposableEmails", json!(false)),
        ("canonicalEmails", json!(false)),
        ("freeEmails", json!(false)),
        ("corporateEmails", json!(false)),
        ("mockNumbers", json!([])),
        ("sessionAlerts", json!(false)),
        ("membershipsUserName", json!(false)),
        ("membershipsUserEmail", json!(false)),
        ("membershipsMfa", json!(false)),
        ("membershipsUserId", json!(false)),
        ("membershipsUserPhone", json!(false)),
        ("membershipsUserAccessedAt", json!(false)),
        ("invalidateSessions", json!(true)),
    ] {
        if (format.before((1, 9, 2)) && matches!(key, "membershipsUserId" | "membershipsUserPhone"))
            || (format.before((1, 6, 0)) && matches!(key, "mockNumbers" | "sessionAlerts"))
        {
            continue;
        }
        let label = if key == "maxSessions" { "SessionsLimit".to_owned() } else { ucfirst(key) };
        output.insert(format!("auth{label}"), auth.get(key).cloned().unwrap_or(default));
    }
    for key in [
        "description",
        "logo",
        "url",
        "legalName",
        "legalCountry",
        "legalState",
        "legalCity",
        "legalAddress",
        "legalTaxId",
    ] {
        output.insert(key.to_owned(), json!(text(&metadata[key])));
    }
    output.insert("webhooks".to_owned(), json!(metadata["webhooks"].as_array().map_or(&[][..], Vec::as_slice)));
    let provider_key = if format.before((1, 5, 0)) { "providers" } else { "oAuthProviders" };
    let providers: Vec<_> = super::providers::PROVIDERS.iter().map(|(id, name)| {
        let provider = &metadata["oAuthProviders"][*id];
        json!({"key": id, "name": name, "appId": text(&provider["appId"]), "secret": "", "enabled": provider["enabled"].as_bool().unwrap_or(false)})
    }).collect();
    output.insert(provider_key.to_owned(), json!(providers));
    if format.before((1, 4, 0)) {
        output.insert("domains".to_owned(), json!([]));
    }
    if format.before((1, 9, 2)) {
        if let Some(reply_to) = output.remove("smtpReplyToEmail") {
            output.insert("smtpReplyTo".to_owned(), reply_to);
        }
        output.remove("smtpReplyToName");
    }
}

pub(super) fn legacy_platform(platform: &Value, format: Format) -> Value {
    let kind = platforms::canonical(text(&platform["type"]));
    let mut model = json!({"$id": text(&platform["$id"]), "$createdAt": text(&platform["$createdAt"]),
        "$updatedAt": text(&platform["$updatedAt"]), "name": text(&platform["name"]), "type": kind});
    let key = text(&platform["key"]);
    let native_property = match kind {
        "android" => Some("applicationId"),
        "apple" => Some("bundleIdentifier"),
        "linux" => Some("packageName"),
        "windows" => Some("packageIdentifierName"),
        _ => None,
    };
    if let Some(property) = native_property.filter(|_| !format.before((1, 9, 0))) {
        model[property] = json!(key);
    } else {
        model["key"] = json!(key);
        model["hostname"] = json!(native_property.map_or_else(|| text(&platform["hostname"]), |_| ""));
    }
    if format.before((1, 9, 0)) {
        model["store"] = json!("");
    }
    model
}

fn ucfirst(key: &str) -> String {
    let mut chars = key.chars();
    chars.next().map_or_else(String::new, |first| format!("{}{}", first.to_ascii_uppercase(), chars.as_str()))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn decode_fingerprint(value: &str) -> Option<Vec<u8>> {
    let hex = value.replace(':', "");
    if hex.len() != 64 || !hex.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    (0..64).step_by(2).map(|start| u8::from_str_radix(&hex[start..start + 2], 16).ok()).collect()
}
