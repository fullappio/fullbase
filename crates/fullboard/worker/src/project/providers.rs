//! Project provider catalogue and configuration model.
//!
//! [`PROVIDERS`] mirrors `app/config/oAuthProviders.php` in order and names; the
//! configuration-coverage proof compares both. The generated
//! `project-oauth2-providers.json` (see `build/console/oauth.rs`) carries the
//! per-provider client-id and secret parameter names, the prompt defaults and
//! the native flags. This module joins the two into one model so a caller can
//! find a provider, read its masked settings, know its legacy flat keys and
//! reject an invalid patch with the reference message.
//!
//! The HTTP surface stays in [`super::oauth2`] and [`super::oauth2::update`].
//! OAuth2 provider-server consent and token endpoints are Cloud-only: the
//! Worker stores provider configuration but has no provider-server transport,
//! so those flows remain explicit `501` responses instead of a silent fallback.
#![allow(dead_code)] // the OAuth2 route reads its generated catalogue directly; this model is its tested reference.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Provider order follows app/config/oAuthProviders.php at the migration reference.
pub(super) const PROVIDERS: &[(&str, &str)] = &[
    ("amazon", "Amazon"),
    ("apple", "Apple"),
    ("appwrite", "Appwrite"),
    ("atlassian", "Atlassian"),
    ("auth0", "Auth0"),
    ("authentik", "Authentik"),
    ("autodesk", "Autodesk"),
    ("bird", "Bird"),
    ("bitbucket", "BitBucket"),
    ("bitly", "Bitly"),
    ("box", "Box"),
    ("cloudflare", "Cloudflare"),
    ("dailymotion", "Dailymotion"),
    ("discord", "Discord"),
    ("disqus", "Disqus"),
    ("dropbox", "Dropbox"),
    ("etsy", "Etsy"),
    ("facebook", "Facebook"),
    ("figma", "Figma"),
    ("fusionauth", "FusionAuth"),
    ("github", "GitHub"),
    ("gitlab", "GitLab"),
    ("google", "Google"),
    ("huggingface", "Hugging Face"),
    ("instagram", "Instagram"),
    ("kakao", "Kakao"),
    ("keycloak", "Keycloak"),
    ("kick", "Kick"),
    ("line", "LINE"),
    ("linear", "Linear"),
    ("linkedin", "LinkedIn"),
    ("microsoft", "Microsoft"),
    ("naver", "Naver"),
    ("netlify", "Netlify"),
    ("notion", "Notion"),
    ("oidc", "OpenID Connect"),
    ("okta", "Okta"),
    ("patreon", "Patreon"),
    ("paypal", "PayPal"),
    ("paypalSandbox", "PayPal Sandbox"),
    ("podio", "Podio"),
    ("railway", "Railway"),
    ("reddit", "Reddit"),
    ("resend", "Resend"),
    ("roblox", "Roblox"),
    ("salesforce", "Salesforce"),
    ("slack", "Slack"),
    ("spotify", "Spotify"),
    ("strava", "Strava"),
    ("stripe", "Stripe"),
    ("tiktok", "TikTok"),
    ("tradeshift", "Tradeshift"),
    ("tradeshiftBox", "Tradeshift Sandbox"),
    ("twitch", "Twitch"),
    ("vercel", "Vercel"),
    ("vipps", "Vipps MobilePay"),
    ("vippsSandbox", "Vipps MobilePay Sandbox"),
    ("vk", "VK"),
    ("webflow", "Webflow"),
    ("wordpress", "WordPress"),
    ("workos", "WorkOS"),
    ("x", "X"),
    ("yahoo", "Yahoo"),
    ("yammer", "Yammer"),
    ("yandex", "Yandex"),
    ("zoho", "Zoho"),
    ("zoom", "Zoom"),
    ("mock", "Mock"),
    ("mock-unverified", "MockUnverified"),
    ("mock-no-email", "MockNoEmail"),
    ("mock-link-only", "MockLinkOnly"),
];

/// Providers that exist only for the local OAuth2 fixtures. They stay in the
/// known-id list so routing validates them, but they are never configurable and
/// never appear in the project provider list.
pub(super) const MOCKS: &[&str] = &["mock", "mock-unverified", "mock-no-email", "mock-link-only"];

/// Legacy flat keys of the project `oAuthProviders` document. The current
/// reader accepts both these and the nested secret object.
pub(super) const LEGACY_FIELDS: &[(&str, &str)] = &[
    ("appId", "Appid"),
    ("secret", "Secret"),
    ("enabled", "Enabled"),
    ("nativeEnabled", "NativeEnabled"),
    ("nativeClientIds", "ClientIds"),
];

#[derive(Deserialize)]
struct Catalog {
    known_ids: Vec<String>,
    providers: Vec<Config>,
    native_mock_ids: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct Config {
    id: String,
    client_id: String,
    secret: String,
    prompt: Option<Vec<String>>,
    prompt_limit: usize,
    prompt_values: Vec<String>,
    native: bool,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/project-oauth2-providers.json")))
        .expect("invalid project provider catalogue")
});

/// One transport a project provider can use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Transport {
    /// Browser OAuth2 authorization-code flow.
    Browser,
    /// Native ID-token flow with one or more client ids (Apple, Google).
    Native,
    /// OAuth2 provider-server consent and token endpoints. Cloud-only; the
    /// Worker intentionally has no implementation and answers `501`.
    ProviderServer,
}

impl Transport {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Native => "native",
            Self::ProviderServer => "provider-server",
        }
    }
}

/// A known provider, published or mock.
#[derive(Clone, Copy, Debug)]
pub(super) struct Provider {
    pub(super) id: &'static str,
    pub(super) name: &'static str,
    config: Option<&'static Config>,
    mock: bool,
}

static REGISTRY: LazyLock<Vec<Provider>> = LazyLock::new(|| {
    PROVIDERS
        .iter()
        .map(|(id, name)| Provider {
            id,
            name,
            config: CATALOG.providers.iter().find(|config| config.id == *id),
            mock: MOCKS.contains(id),
        })
        .collect()
});

/// Every known provider in reference order.
pub(super) fn all() -> &'static [Provider] {
    &REGISTRY
}

/// A provider by id, including the mock fixtures.
pub(super) fn find(id: &str) -> Option<&'static Provider> {
    REGISTRY.iter().find(|provider| provider.id == id)
}

/// Whether the id belongs to the reference catalogue.
pub(super) fn known(id: &str) -> bool {
    find(id).is_some()
}

/// The configured providers in reference order. Mock fixtures are excluded.
pub(super) fn published() -> impl Iterator<Item = &'static Provider> {
    REGISTRY.iter().filter(|provider| provider.published())
}

/// The mock providers that implement the native ID-token flow.
pub(super) fn native_mock_ids() -> &'static [String] {
    &CATALOG.native_mock_ids
}

impl Provider {
    /// Whether the reference exposes this provider in the project settings API.
    pub(super) fn published(&self) -> bool {
        self.config.is_some()
    }

    /// Whether this is a local fixture provider.
    pub(super) fn mock(&self) -> bool {
        self.mock
    }

    pub(super) fn client_id(&self) -> Option<&'static str> {
        self.config.map(|config| config.client_id.as_str())
    }

    pub(super) fn secret(&self) -> Option<&'static str> {
        self.config.map(|config| config.secret.as_str())
    }

    /// `true` when the provider supports native sign-in with a client-id list.
    pub(super) fn native(&self) -> bool {
        self.config.is_some_and(|config| config.native)
    }

    /// The stored prompt when the provider accepts one, otherwise `None`.
    pub(super) fn prompt(&self) -> Option<&'static [String]> {
        self.config.and_then(|config| config.prompt.as_deref())
    }

    pub(super) fn prompt_values(&self) -> &'static [String] {
        self.config.map(|config| config.prompt_values.as_slice()).unwrap_or_default()
    }

    pub(super) fn prompt_limit(&self) -> usize {
        self.config.map(|config| config.prompt_limit).unwrap_or_default()
    }

    /// The `oAuthProviders` key for a legacy suffix (`Appid`, `Secret`, …).
    pub(super) fn key(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.id)
    }

    /// The legacy flat key for a current argument (`appId`, `secret`, …).
    pub(super) fn legacy_key(&self, field: &str) -> Option<String> {
        LEGACY_FIELDS.iter().find(|(current, _)| *current == field).map(|(_, suffix)| self.key(suffix))
    }

    /// Extra settings a provider reads from its secret object. The first value
    /// is the public argument, the second the storage key inside the secret.
    pub(super) fn extra_fields(&self) -> &'static [(&'static str, &'static str)] {
        match self.id {
            "apple" => &[("keyId", "keyID"), ("teamId", "teamID")],
            "auth0" => &[("endpoint", "auth0Domain")],
            "authentik" => &[("endpoint", "authentikDomain")],
            "fusionauth" => &[("endpoint", "fusionAuthDomain")],
            "gitlab" => &[("endpoint", "endpoint")],
            "keycloak" => &[("endpoint", "keycloakDomain"), ("realmName", "keycloakRealm")],
            "microsoft" => &[("tenant", "tenantID")],
            "oidc" => &[
                ("wellKnownURL", "wellKnownEndpoint"),
                ("authorizationURL", "authorizationEndpoint"),
                ("tokenURL", "tokenEndpoint"),
                ("userInfoURL", "userInfoEndpoint"),
            ],
            "okta" => &[("domain", "oktaDomain"), ("authorizationServerId", "authorizationServerId")],
            _ => &[],
        }
    }

    /// Input aliases kept for older clients.
    pub(super) fn input_aliases(&self) -> &'static [(&'static str, &'static str)] {
        match self.id {
            "oidc" => &[("tokenUrl", "tokenURL"), ("userInfoUrl", "userInfoURL")],
            _ => &[],
        }
    }

    /// Response aliases used before `1.9.4`.
    pub(super) fn response_aliases(&self) -> &'static [(&'static str, &'static str)] {
        match self.id {
            "oidc" => &[("tokenURL", "tokenUrl"), ("userInfoURL", "userInfoUrl")],
            _ => &[],
        }
    }

    /// Transports the provider exposes for project sign-in.
    pub(super) fn transports(&self) -> &'static [Transport] {
        match (self.published(), self.native()) {
            (true, true) => &[Transport::Browser, Transport::Native],
            (true, false) => &[Transport::Browser],
            (false, _) => &[],
        }
    }

    /// Transports that are intentionally absent. Provider-server flows are
    /// Cloud-only for every published provider; a mock fixture has no
    /// configuration transport at all.
    pub(super) fn unsupported_transports(&self) -> &'static [Transport] {
        match self.published() {
            true => &[Transport::ProviderServer],
            false => &[Transport::Browser, Transport::Native, Transport::ProviderServer],
        }
    }

    /// The raw secret slot, which may still hold a legacy plain string.
    pub(super) fn raw_secret<'a>(&self, settings: &'a Map<String, Value>) -> &'a str {
        settings.get(&self.key("Secret")).and_then(Value::as_str).unwrap_or_default()
    }

    /// The secret as an object. Older flat values are wrapped under
    /// `clientSecret` the same way the reference read path does.
    pub(super) fn secret_object(&self, settings: &Map<String, Value>) -> Map<String, Value> {
        let raw = self.raw_secret(settings);
        let decoded: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        if let Some(object) = decoded.as_object() {
            return object.clone();
        }
        if (self.extra_fields().is_empty() || self.id == "google") && !raw.is_empty() {
            return Map::from_iter([("clientSecret".to_owned(), json!(raw))]);
        }
        Map::new()
    }

    /// The masked public view. Credentials are write-only and always empty;
    /// missing values fall back to the reference defaults. Mock fixtures have
    /// no view.
    pub(super) fn view(&self, settings: &Map<String, Value>) -> Option<Value> {
        let config = self.config?;
        let mut result = json!({
            "$id": self.id,
            "enabled": enabled(settings, &self.key("Enabled")),
        });
        result[config.client_id.as_str()] = json!(self.client_id_value(settings));
        result[config.secret.as_str()] = json!("");
        let secret = self.secret_object(settings);
        if let Some(default) = &config.prompt {
            result["prompt"] = parameter_list(secret.get("prompt")).unwrap_or_else(|| json!(default));
        }
        if config.native {
            result["nativeEnabled"] = json!(enabled(settings, &self.key("NativeEnabled")));
            result["nativeClientIds"] =
                parameter_list(settings.get(&self.key("ClientIds"))).unwrap_or_else(|| json!([]));
        }
        for (field, storage) in self.extra_fields() {
            result[*field] = json!(secret.get(*storage).and_then(Value::as_str).unwrap_or_default());
        }
        if self.id == "oidc" {
            result["maxAge"] = json!(secret.get("maxAge").and_then(Value::as_i64));
        }
        Some(result)
    }

    /// The view of an unconfigured provider.
    pub(super) fn defaults(&self) -> Option<Value> {
        self.view(&Map::new())
    }

    fn client_id_value(&self, settings: &Map<String, Value>) -> String {
        settings.get(&self.key("Appid")).and_then(Value::as_str).unwrap_or_default().to_owned()
    }

    /// Parses a patch against this provider's declared fields. This is the
    /// structural half of validation: types, lengths, URLs, domains, prompt
    /// membership and `maxAge`.
    pub(super) fn patch(&self, data: &Map<String, Value>) -> std::result::Result<Patch, String> {
        let config = self.config.ok_or_else(|| format!("The `{}` provider is not configurable.", self.id))?;
        let apple = self.id == "apple";
        let client_id = text(data, &config.client_id, 256)?;
        let credential = text(data, &config.secret, if apple { 4096 } else { 512 })?;
        let enabled = boolean(data, "enabled")?;
        let native_enabled = if config.native { boolean(data, "nativeEnabled")? } else { None };
        let native_ids = if config.native { strings(data, "nativeClientIds", 20)? } else { None };
        let mut fields = Map::new();
        for (field, storage) in self.extra_fields() {
            let alias = self.input_aliases().iter().find(|(_, target)| target == field).map(|(alias, _)| *alias);
            let Some(value) = supplied(data, field).or_else(|| alias.and_then(|alias| supplied(data, alias))) else {
                continue;
            };
            let value = value.as_str().ok_or_else(|| invalid(field, "Value must be a valid string"))?;
            if matches!(*field, "wellKnownURL" | "authorizationURL" | "tokenURL" | "userInfoURL")
                || (self.id == "gitlab" && *field == "endpoint")
            {
                if !value.is_empty()
                    && !worker::Url::parse(value).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                {
                    return Err(invalid(field, "Value must be a valid URL"));
                }
            } else if value.chars().count() > 256 {
                return Err(invalid(field, "Value must be a valid string and no longer than 256 chars"));
            } else if *field == "domain" && !value.is_empty() && !is_domain(value) {
                return Err(invalid(field, "Value must be a valid domain"));
            }
            fields.insert((*storage).to_owned(), json!(value));
        }
        if config.prompt.is_some()
            && let Some(prompt) = strings(data, "prompt", config.prompt_limit)?
        {
            if prompt.iter().any(|value| !config.prompt_values.contains(value)) {
                return Err(invalid("prompt", &format!("Value must be one of ({})", config.prompt_values.join(", "))));
            }
            if prompt.len() > 1 && prompt.iter().any(|value| value == "none") {
                return Err("When \"none\" is used as a prompt value, it must be the only element in the array.".into());
            }
            if self.id == "google" && prompt.is_empty() {
                return Err("Prompt array cannot be empty.".into());
            }
            fields.insert("prompt".to_owned(), json!(prompt));
        }
        if self.id == "oidc"
            && let Some(max) = supplied(data, "maxAge")
        {
            let max = max
                .as_i64()
                .or_else(|| max.as_str()?.parse().ok())
                .filter(|value| *value >= 0)
                .ok_or_else(|| invalid("maxAge", "Value must be an integer between 0 and 9223372036854775807"))?;
            fields.insert("maxAge".to_owned(), json!(max));
        }
        Ok(Patch { client_id, credential, enabled, native_enabled, native_ids, fields })
    }

    /// The semantic half of validation: endpoint rotation, native enablement
    /// and the provider-specific requirements checked locally before the
    /// signed-in enable path. The route performs no network probe here.
    pub(super) fn check(&self, patch: &Patch, settings: &Map<String, Value>) -> std::result::Result<(), String> {
        let config = self.config.expect("checked provider configuration");
        let secret = self.secret_object(settings);
        let app_id = patch
            .client_id
            .clone()
            .or_else(|| settings.get(&self.key("Appid")).and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        let credential = match &patch.credential {
            Some(value) => value.clone(),
            None => match secret.get("clientSecret") {
                Some(value) => value.as_str().unwrap_or_default().to_owned(),
                None => self.raw_secret(settings).to_owned(),
            },
        };
        let require_new_secret =
            matches!(self.id, "auth0" | "authentik" | "fusionauth" | "gitlab" | "keycloak" | "oidc" | "okta");
        if require_new_secret
            && patch.credential.is_none()
            && !php_empty(secret.get("clientSecret").and_then(Value::as_str).unwrap_or_default())
            && self.extra_fields().iter().any(|(_, storage)| {
                patch
                    .fields
                    .get(*storage)
                    .is_some_and(|new| new.as_str() != secret.get(*storage).and_then(Value::as_str))
            })
        {
            return Err(format!("Param \"{}\" is required when changing the provider endpoint.", config.secret));
        }
        let native_ids = patch.native_ids.clone().unwrap_or_else(|| {
            settings
                .get(&self.key("ClientIds"))
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default()
        });
        if patch.native_enabled == Some(true) && php_empty(&app_id) && !native_ids.iter().any(|value| !php_empty(value))
        {
            return Err("A client ID or at least one native client ID is required when enabling native sign-in, so tokens can be matched to your app.".into());
        }
        if patch.enabled == Some(true) {
            if self.id == "oidc" && !nonempty(self.field(patch, &secret, "wellKnownEndpoint")) {
                let complete = ["authorizationEndpoint", "tokenEndpoint", "userInfoEndpoint"]
                    .iter()
                    .all(|key| nonempty(self.field(patch, &secret, key)));
                if !complete {
                    return Err("Enabling OpenID Connect requires either wellKnownURL, or all of authorizationURL, tokenURL, and userInfoURL.".into());
                }
            }
            if self.id == "okta" && !nonempty(self.field(patch, &secret, "oktaDomain")) {
                return Err("Domain is required when enabling Okta OAuth2 provider.".into());
            }
        }
        // `Base::persistCredentials()` also tries an implicit enable when the
        // request says nothing about either sign-in method, but it swallows that
        // failure: only an explicit `enabled: true` reports why it cannot enable.
        if patch.enabled == Some(true) {
            if php_empty(&app_id) || php_empty(&credential) {
                return Err("Could not enable OAuth2 provider: Client ID and Client Secret are required when enabling OAuth2 provider.".into());
            }
            if let Some((field, message)) = self.required_field() {
                if !nonempty(self.field(patch, &secret, field)) {
                    return Err(format!("Could not enable OAuth2 provider: {message}"));
                }
            }
        }
        Ok(())
    }

    /// Parse then check a patch, matching the order the route uses.
    pub(super) fn validate(
        &self,
        data: &Map<String, Value>,
        settings: &Map<String, Value>,
    ) -> std::result::Result<(), String> {
        let patch = self.patch(data)?;
        self.check(&patch, settings)
    }

    fn field<'a>(&self, patch: &'a Patch, secret: &'a Map<String, Value>, key: &str) -> &'a Value {
        patch.fields.get(key).or_else(|| secret.get(key)).unwrap_or(&Value::Null)
    }

    fn required_field(&self) -> Option<(&'static str, &'static str)> {
        match self.id {
            "authentik" => Some(("authentikDomain", "Authentik endpoint is required.")),
            "fusionauth" => Some(("fusionAuthDomain", "FusionAuth endpoint is required.")),
            "keycloak" => Some(("keycloakDomain", "Keycloak endpoint is required.")),
            "microsoft" => Some(("tenantID", "Microsoft tenant is required.")),
            _ => None,
        }
    }
}

/// A parsed provider patch.
#[derive(Debug, Default)]
pub(super) struct Patch {
    pub(super) client_id: Option<String>,
    pub(super) credential: Option<String>,
    pub(super) enabled: Option<bool>,
    pub(super) native_enabled: Option<bool>,
    pub(super) native_ids: Option<Vec<String>>,
    /// Validated extra fields, keyed by storage name.
    pub(super) fields: Map<String, Value>,
}

fn enabled(settings: &Map<String, Value>, key: &str) -> bool {
    settings.get(key).and_then(Value::as_bool).unwrap_or_default()
}

fn parameter_list(value: Option<&Value>) -> Option<Value> {
    value.filter(|value| value.as_array().is_some_and(|items| items.iter().all(Value::is_string))).cloned()
}

/// `Utopia\Validator\Domain::isValid()` with its default `hostnames: true`, as
/// the reference provider routes construct it (`new Domain(allowEmpty: true)`):
/// `filter_var($value, FILTER_VALIDATE_DOMAIN, FILTER_FLAG_HOSTNAME)` and no
/// trailing `.` or `-`. That is at most 253 bytes of dot-separated labels of 1
/// to 63 ASCII letters, digits or hyphens, each starting and ending with a
/// letter or a digit. `"0"` is PHP-`empty()` and therefore refused.
pub(super) fn is_domain(value: &str) -> bool {
    !value.is_empty()
        && value != "0"
        && value.len() <= 253
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

fn invalid(field: &str, reason: &str) -> String {
    format!("Invalid `{field}` param: {reason}")
}

fn supplied<'a>(data: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    data.get(name).filter(|value| !value.is_null())
}

fn text(data: &Map<String, Value>, name: &str, limit: usize) -> std::result::Result<Option<String>, String> {
    supplied(data, name)
        .map(|value| {
            value
                .as_str()
                .filter(|value| value.chars().count() <= limit)
                .map(str::to_owned)
                .ok_or_else(|| invalid(name, &format!("Value must be a valid string and no longer than {limit} chars")))
        })
        .transpose()
}

fn boolean(data: &Map<String, Value>, name: &str) -> std::result::Result<Option<bool>, String> {
    supplied(data, name)
        .map(|value| match value {
            Value::Bool(value) => Ok(*value),
            Value::String(value) if value == "true" || value == "1" => Ok(true),
            Value::String(value) if value == "false" || value == "0" => Ok(false),
            _ => Err(invalid(name, "Value must be a valid boolean")),
        })
        .transpose()
}

fn strings(data: &Map<String, Value>, name: &str, limit: usize) -> std::result::Result<Option<Vec<String>>, String> {
    supplied(data, name)
        .map(|value| {
            let err = || invalid(name, &format!("Value must be an array with no more than {limit} items"));
            value
                .as_array()
                .filter(|items| items.len() <= limit)
                .ok_or_else(err)?
                .iter()
                .map(|value| {
                    value.as_str().filter(|text| text.chars().count() <= 256).map(str::to_owned).ok_or_else(err)
                })
                .collect()
        })
        .transpose()
}

fn php_empty(value: &str) -> bool {
    value.is_empty() || value == "0"
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !php_empty(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("settings object")
    }

    fn view(id: &str, settings: Value) -> Value {
        find(id).and_then(|provider| provider.view(&map(settings))).expect("published provider view")
    }

    #[test]
    fn provider_order_matches_the_generated_catalogue() {
        let ids: Vec<&str> = PROVIDERS.iter().map(|(id, _)| *id).collect();
        let known: Vec<&str> = CATALOG.known_ids.iter().map(String::as_str).collect();
        assert_eq!(ids, known);
        assert_eq!(all().len(), PROVIDERS.len());
        assert_eq!(all().first().map(|provider| provider.id), Some("amazon"));
        assert_eq!(all().last().map(|provider| provider.id), Some("mock-link-only"));
        assert_eq!(find("paypalSandbox").map(|provider| provider.name), Some("PayPal Sandbox"));
    }

    #[test]
    fn published_providers_exclude_mock_fixtures() {
        let published: Vec<&str> = published().map(|provider| provider.id).collect();
        let configured: Vec<&str> = CATALOG.providers.iter().map(|config| config.id.as_str()).collect();
        assert_eq!(published, configured);
        assert_eq!(published.len(), 66);
        assert!(!published.iter().any(|id| MOCKS.contains(id)));
    }

    #[test]
    fn views_mask_credentials_and_render_defaults() {
        let google = view("google", json!({}));
        assert_eq!(google["$id"], json!("google"));
        assert_eq!(google["enabled"], json!(false));
        assert_eq!(google["clientId"], json!(""));
        assert_eq!(google["clientSecret"], json!(""));
        assert_eq!(google["prompt"], json!(["consent"]));
        assert_eq!(google["nativeEnabled"], json!(false));
        assert_eq!(google["nativeClientIds"], json!([]));

        let github = view("github", json!({}));
        assert_eq!(github["prompt"], json!([]));
        assert_eq!(github["clientSecret"], json!(""));

        let apple = view("apple", json!({}));
        assert_eq!(apple["serviceId"], json!(""));
        assert_eq!(apple["p8File"], json!(""));
        assert_eq!(apple["keyId"], json!(""));
        assert_eq!(apple["teamId"], json!(""));

        let oidc = view("oidc", json!({}));
        assert_eq!(oidc["maxAge"], Value::Null);
        assert_eq!(oidc["wellKnownURL"], json!(""));
        assert_eq!(oidc["authorizationURL"], json!(""));
        assert_eq!(oidc["tokenURL"], json!(""));
        assert_eq!(oidc["userInfoURL"], json!(""));
    }

    #[test]
    fn views_read_legacy_flat_settings() {
        let github =
            view("github", json!({"githubAppid": "legacy-id", "githubSecret": "legacy-secret", "githubEnabled": true}));
        assert_eq!(github["clientId"], json!("legacy-id"));
        assert_eq!(github["enabled"], json!(true));
        assert_eq!(github["clientSecret"], json!(""));
        assert!(!github.to_string().contains("legacy-secret"));

        let apple = view(
            "apple",
            json!({
                "appleAppid": "service",
                "appleSecret": "{\"clientSecret\":\"private\",\"keyID\":\"KEY\",\"teamID\":\"TEAM\"}",
                "appleEnabled": true,
                "appleNativeEnabled": true,
                "appleClientIds": ["bundle-id"],
            }),
        );
        assert_eq!(apple["keyId"], json!("KEY"));
        assert_eq!(apple["teamId"], json!("TEAM"));
        assert_eq!(apple["nativeEnabled"], json!(true));
        assert_eq!(apple["nativeClientIds"], json!(["bundle-id"]));
    }

    #[test]
    fn provider_fields_match_the_reference_actions() {
        assert_eq!(find("apple").expect("apple").extra_fields(), &[("keyId", "keyID"), ("teamId", "teamID")]);
        assert_eq!(find("microsoft").expect("microsoft").secret(), Some("applicationSecret"));
        assert_eq!(find("gitlab").expect("gitlab").client_id(), Some("applicationId"));
        assert_eq!(find("bitbucket").expect("bitbucket").client_id(), Some("key"));
        assert_eq!(find("okta").expect("okta").extra_fields().len(), 2);
        assert_eq!(find("oidc").expect("oidc").extra_fields().len(), 4);
        assert!(find("github").expect("github").extra_fields().is_empty());
        assert_eq!(
            find("oidc").expect("oidc").input_aliases(),
            &[("tokenUrl", "tokenURL"), ("userInfoUrl", "userInfoURL")]
        );
        assert_eq!(
            find("oidc").expect("oidc").response_aliases(),
            &[("tokenURL", "tokenUrl"), ("userInfoURL", "userInfoUrl")]
        );
    }

    #[test]
    fn legacy_keys_cover_every_flat_field() {
        let github = find("github").expect("github");
        assert_eq!(github.legacy_key("appId").as_deref(), Some("githubAppid"));
        assert_eq!(github.legacy_key("secret").as_deref(), Some("githubSecret"));
        assert_eq!(github.legacy_key("enabled").as_deref(), Some("githubEnabled"));
        assert_eq!(github.legacy_key("nativeEnabled").as_deref(), Some("githubNativeEnabled"));
        assert_eq!(github.legacy_key("nativeClientIds").as_deref(), Some("githubClientIds"));
        assert_eq!(github.legacy_key("missing"), None);
    }

    #[test]
    fn native_and_mock_transports_are_explicit() {
        assert_eq!(find("google").expect("google").transports(), &[Transport::Browser, Transport::Native]);
        assert_eq!(find("github").expect("github").transports(), &[Transport::Browser]);
        assert_eq!(find("github").expect("github").unsupported_transports(), &[Transport::ProviderServer]);
        let mock = find("mock").expect("mock");
        assert!(mock.mock());
        assert!(!mock.published());
        assert!(mock.view(&Map::new()).is_none());
        assert!(mock.transports().is_empty());
        assert_eq!(mock.unsupported_transports(), &[Transport::Browser, Transport::Native, Transport::ProviderServer]);
        assert_eq!(native_mock_ids(), ["mock", "mock-unverified"]);
        assert_eq!(Transport::ProviderServer.as_str(), "provider-server");
        assert!(!known("unknown-provider"));
    }

    #[test]
    fn patches_validate_types_lengths_urls_and_domains() {
        let github = find("github").expect("github");
        assert_eq!(
            github.patch(&map(json!({"clientId": 7}))).expect_err("type"),
            "Invalid `clientId` param: Value must be a valid string and no longer than 256 chars"
        );
        assert_eq!(
            github.patch(&map(json!({"clientId": "x".repeat(257)}))).expect_err("length"),
            "Invalid `clientId` param: Value must be a valid string and no longer than 256 chars"
        );
        assert_eq!(
            github.patch(&map(json!({"enabled": "maybe"}))).expect_err("boolean"),
            "Invalid `enabled` param: Value must be a valid boolean"
        );
        let oidc = find("oidc").expect("oidc");
        assert_eq!(
            oidc.patch(&map(json!({"authorizationURL": "not a url"}))).expect_err("url"),
            "Invalid `authorizationURL` param: Value must be a valid URL"
        );
        let okta = find("okta").expect("okta");
        assert_eq!(
            okta.patch(&map(json!({"domain": "not a domain"}))).expect_err("domain"),
            "Invalid `domain` param: Value must be a valid domain"
        );
        assert_eq!(
            okta.patch(&map(json!({"domain": "https://trial-6400025.okta.com/"}))).expect_err("url as domain"),
            "Invalid `domain` param: Value must be a valid domain"
        );
        assert!(okta.patch(&map(json!({"domain": "trial-6400025.okta.com"}))).is_ok());
        assert!(okta.patch(&map(json!({"domain": ""}))).is_ok(), "allowEmpty");
        assert!(is_domain("localhost") && is_domain("a-b.c1"));
        for invalid in ["0", "a..b", ".a", "a.", "a-", "-a.b", "a-.b", "a_b.c", "é.com", &"a".repeat(64)] {
            assert!(!is_domain(invalid), "{invalid} is not a domain");
        }
        assert_eq!(
            oidc.patch(&map(json!({"maxAge": -1}))).expect_err("maxAge"),
            "Invalid `maxAge` param: Value must be an integer between 0 and 9223372036854775807"
        );
    }

    #[test]
    fn prompt_rules_match_the_reference() {
        let google = find("google").expect("google");
        assert_eq!(
            google.patch(&map(json!({"prompt": ["unknown"]}))).expect_err("value"),
            "Invalid `prompt` param: Value must be one of (none, consent, select_account)"
        );
        assert_eq!(
            google.patch(&map(json!({"prompt": ["none", "consent"]}))).expect_err("none"),
            "When \"none\" is used as a prompt value, it must be the only element in the array."
        );
        assert_eq!(google.patch(&map(json!({"prompt": []}))).expect_err("empty"), "Prompt array cannot be empty.");
        assert!(google.patch(&map(json!({"prompt": ["consent", "select_account"]}))).is_ok());
        assert!(find("github").expect("github").patch(&map(json!({"prompt": ["select_account"]}))).is_ok());
    }

    #[test]
    fn endpoint_rotation_requires_a_new_secret() {
        let oidc = find("oidc").expect("oidc");
        let settings = map(json!({"oidcSecret": "{\"clientSecret\":\"stored\"}"}));
        assert_eq!(
            oidc.validate(&map(json!({"tokenURL": "https://issuer.example.test/token"})), &settings)
                .expect_err("endpoint rotation"),
            "Param \"clientSecret\" is required when changing the provider endpoint."
        );
        assert!(
            oidc.validate(
                &map(json!({"tokenUrl": "https://issuer.example.test/token", "clientSecret": "replacement"})),
                &settings
            )
            .is_ok()
        );
        let gitlab = find("gitlab").expect("gitlab");
        assert_eq!(
            gitlab
                .validate(
                    &map(json!({"endpoint": "https://gitlab.example.test"})),
                    &map(json!({"gitlabSecret": "{\"clientSecret\":\"stored\"}"}))
                )
                .expect_err("gitlab rotation"),
            "Param \"secret\" is required when changing the provider endpoint."
        );
    }

    #[test]
    fn enable_checks_cover_native_discovery_okta_and_local_requirements() {
        let google = find("google").expect("google");
        assert_eq!(
            google.validate(&map(json!({"nativeEnabled": true})), &Map::new()).expect_err("native"),
            "A client ID or at least one native client ID is required when enabling native sign-in, so tokens can be matched to your app."
        );
        assert!(
            google
                .validate(&map(json!({"nativeEnabled": true, "nativeClientIds": ["bundle-id"]})), &Map::new())
                .is_ok()
        );
        assert_eq!(
            google.validate(&map(json!({"enabled": true})), &Map::new()).expect_err("credentials"),
            "Could not enable OAuth2 provider: Client ID and Client Secret are required when enabling OAuth2 provider."
        );
        // An implicit enable that cannot complete is swallowed (Base::persistCredentials()).
        assert!(google.validate(&map(json!({"clientId": "id"})), &Map::new()).is_ok());
        let oidc = find("oidc").expect("oidc");
        assert_eq!(
            oidc.validate(&map(json!({"enabled": true})), &Map::new()).expect_err("discovery"),
            "Enabling OpenID Connect requires either wellKnownURL, or all of authorizationURL, tokenURL, and userInfoURL."
        );
        let okta = find("okta").expect("okta");
        let okta_settings = map(json!({"oktaAppid": "id", "oktaSecret": "{\"clientSecret\":\"secret\"}"}));
        assert_eq!(
            okta.validate(&map(json!({"enabled": true})), &okta_settings).expect_err("okta"),
            "Domain is required when enabling Okta OAuth2 provider."
        );
        let microsoft = find("microsoft").expect("microsoft");
        let microsoft_settings =
            map(json!({"microsoftAppid": "id", "microsoftSecret": "{\"clientSecret\":\"secret\"}"}));
        assert_eq!(
            microsoft.validate(&map(json!({"enabled": true})), &microsoft_settings).expect_err("tenant"),
            "Could not enable OAuth2 provider: Microsoft tenant is required."
        );
        let discord = find("discord").expect("discord");
        assert!(discord.validate(&map(json!({"clientId": "id", "clientSecret": "secret"})), &Map::new()).is_ok());
        assert!(
            discord
                .validate(
                    &map(json!({"enabled": true})),
                    &map(json!({"discordAppid": "id", "discordSecret": "{\"clientSecret\":\"secret\"}"}))
                )
                .is_ok()
        );
    }

    #[test]
    fn settings_are_scoped_to_the_map_they_are_read_from() {
        let a = map(
            json!({"githubAppid": "a-id", "githubSecret": "{\"clientSecret\":\"a-secret\"}", "githubEnabled": true}),
        );
        let b = map(
            json!({"githubAppid": "b-id", "githubSecret": "{\"clientSecret\":\"b-secret\"}", "githubEnabled": false}),
        );
        let github = find("github").expect("github");
        let first = github.view(&a).expect("view a");
        let second = github.view(&b).expect("view b");
        assert_eq!(first["clientId"], json!("a-id"));
        assert_eq!(first["enabled"], json!(true));
        assert_eq!(second["clientId"], json!("b-id"));
        assert_eq!(second["enabled"], json!(false));
        assert!(!first.to_string().contains("a-secret"));
        assert!(!second.to_string().contains("b-secret"));
        assert_eq!(github.secret_object(&a)["clientSecret"], json!("a-secret"), "a provider view never crosses maps");
        assert_eq!(github.secret_object(&b)["clientSecret"], json!("b-secret"));
    }

    #[test]
    fn mock_providers_are_not_configurable() {
        let mock = find("mock").expect("mock");
        assert_eq!(mock.patch(&Map::new()).expect_err("patch"), "The `mock` provider is not configurable.");
    }
}
