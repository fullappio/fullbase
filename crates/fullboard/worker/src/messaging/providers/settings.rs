use serde_json::{Map, Value};

use crate::account::{authenticate::valid_email, users::valid_phone};

use super::Provider;

const APNS_FIELDS: &[&str] = &["authKey", "authKeyId", "teamId", "bundleId"];
const EMAIL_FIELDS: &[&str] = &["fromName", "fromEmail", "replyToName", "replyToEmail"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Apns,
    Appwrite,
    BirdEmail,
    BirdSms,
    Fcm,
    Mailgun,
    Msg91,
    Resend,
    Sendgrid,
    Ses,
    Smtp,
    Telesign,
    Textmagic,
    Twilio,
    Vonage,
}

impl Kind {
    pub(super) fn resolve(path: &str) -> Option<Self> {
        match path {
            "apns" => Some(Self::Apns),
            "appwrite" => Some(Self::Appwrite),
            "bird-email" => Some(Self::BirdEmail),
            "bird-sms" => Some(Self::BirdSms),
            "fcm" => Some(Self::Fcm),
            "mailgun" => Some(Self::Mailgun),
            "msg91" => Some(Self::Msg91),
            "resend" => Some(Self::Resend),
            "sendgrid" => Some(Self::Sendgrid),
            "ses" => Some(Self::Ses),
            "smtp" => Some(Self::Smtp),
            "telesign" => Some(Self::Telesign),
            "textmagic" => Some(Self::Textmagic),
            "twilio" => Some(Self::Twilio),
            "vonage" => Some(Self::Vonage),
            _ => None,
        }
    }

    pub(super) fn provider(self) -> &'static str {
        match self {
            Self::Apns => "apns",
            Self::Appwrite => "appwrite",
            Self::BirdEmail | Self::BirdSms => "bird",
            Self::Fcm => "fcm",
            Self::Mailgun => "mailgun",
            Self::Msg91 => "msg91",
            Self::Resend => "resend",
            Self::Sendgrid => "sendgrid",
            Self::Ses => "ses",
            Self::Smtp => "smtp",
            Self::Telesign => "telesign",
            Self::Textmagic => "textmagic",
            Self::Twilio => "twilio",
            Self::Vonage => "vonage",
        }
    }

    pub(super) fn channel(self) -> &'static str {
        match self {
            Self::Apns | Self::Appwrite | Self::Fcm => "push",
            Self::BirdEmail | Self::Mailgun | Self::Resend | Self::Sendgrid | Self::Ses | Self::Smtp => "email",
            Self::BirdSms | Self::Msg91 | Self::Telesign | Self::Textmagic | Self::Twilio | Self::Vonage => "sms",
        }
    }

    pub(super) fn matches(self, provider: &Provider) -> bool {
        provider.provider == self.provider()
            && (!matches!(self, Self::BirdSms | Self::BirdEmail) || provider.channel == self.channel())
    }

    fn credential_fields(self) -> &'static [&'static str] {
        match self {
            Self::Apns => APNS_FIELDS,
            Self::Appwrite => &[],
            Self::BirdEmail | Self::BirdSms | Self::Resend | Self::Sendgrid => &["apiKey"],
            Self::Fcm => &["serviceAccountJSON"],
            Self::Mailgun => &["isEuRegion", "apiKey", "domain"],
            Self::Msg91 => &["templateId", "senderId", "authKey"],
            Self::Ses => &["accessKey", "secretKey", "region"],
            Self::Smtp => &["host", "port", "username", "password"],
            Self::Telesign => &["customerId", "apiKey"],
            Self::Textmagic => &["username", "apiKey"],
            Self::Twilio => &["accountSid", "authToken"],
            Self::Vonage => &["apiKey", "apiSecret"],
        }
    }

    fn option_fields(self) -> &'static [&'static str] {
        match self {
            Self::Apns => &["sandbox"],
            Self::Appwrite => &["qos", "expiry"],
            Self::Fcm | Self::Msg91 => &[],
            Self::BirdEmail | Self::Mailgun | Self::Resend | Self::Sendgrid | Self::Ses => EMAIL_FIELDS,
            Self::Smtp => &["fromName", "fromEmail", "replyToName", "replyToEmail", "encryption", "autoTLS", "mailer"],
            Self::BirdSms | Self::Telesign | Self::Textmagic | Self::Twilio | Self::Vonage => &["from"],
        }
    }

    pub(super) fn enabled_by_default(self) -> bool {
        self == Self::Appwrite
    }

    pub(super) fn fields(self) -> Vec<&'static str> {
        ["providerId", "name", "enabled"]
            .into_iter()
            .chain(self.credential_fields().iter().chain(self.option_fields()).copied())
            .collect()
    }

    fn ready(self, credentials: &Map<String, Value>, options: &Map<String, Value>, create: bool) -> bool {
        if self == Self::Smtp {
            return credentials.contains_key("host") && nonempty(options.get("fromEmail"));
        }
        let required = self.credential_fields().iter();
        let complete = if self == Self::Ses || self == Self::BirdEmail && !create {
            required.into_iter().all(|key| nonempty(credentials.get(*key)))
        } else {
            required.into_iter().all(|key| credentials.contains_key(*key))
        };
        let sender = match self {
            Self::BirdEmail | Self::Ses => nonempty(options.get("fromEmail")),
            Self::Mailgun | Self::Resend | Self::Sendgrid => {
                if create {
                    nonempty(options.get("fromEmail"))
                } else {
                    options.contains_key("fromEmail")
                }
            }
            Self::BirdSms | Self::Telesign | Self::Textmagic | Self::Twilio | Self::Vonage => {
                options.contains_key("from")
            }
            _ => true,
        };
        complete && sender
    }
}

type Invalid = (&'static str, String);

pub(super) struct Settings {
    name: Option<String>,
    enabled: Option<bool>,
    credentials: Map<String, Value>,
    options: Map<String, Value>,
}

pub(super) enum ApplyError {
    MissingCredentials,
    InvalidServiceAccount(String),
}

impl Settings {
    pub(super) fn parse(kind: Kind, input: &Map<String, Value>, create: bool) -> Result<Self, Invalid> {
        let name = text(input, "name", 128)?;
        if create && name.is_none() {
            return Err(("name", "Value must be a valid string and at least 1 chars".into()));
        }
        let mut credentials = Map::new();
        for &field in kind.credential_fields() {
            let value = match field {
                "isEuRegion" => boolean(input, field)?.map(Value::Bool),
                "port" => match input.get(field).filter(|value| !value.is_null()) {
                    None => create.then_some(Value::from(587)),
                    Some(value) => {
                        let port = value.as_i64().or_else(|| value.as_str()?.parse().ok());
                        Some(
                            port.filter(|port| (1..=65535).contains(port))
                                .ok_or_else(|| (field, "Value must be an integer between 1 and 65535".into()))?
                                .into(),
                        )
                    }
                },
                "serviceAccountJSON" => input
                    .get(field)
                    .filter(|value| !value.is_null())
                    .map(service_account)
                    .transpose()
                    // `Nullable(FCM)` on both Fcm/Create.php and Fcm/Update.php
                    // appends " or null" to the inner description.
                    .map_err(|message| (field, format!("{message} or null")))?,
                _ => text(input, field, if field == "region" { 128 } else { 0 })?
                    .filter(|value| value != "0" || create && matches!(field, "username" | "password"))
                    .or_else(|| (create && matches!(field, "username" | "password")).then(String::new))
                    .map(Value::String),
            };
            if let Some(value) = value {
                credentials.insert(field.into(), value);
            }
        }
        let mut options = Map::new();
        for &field in kind.option_fields() {
            let value = match field {
                "sandbox" => boolean(input, field)?.or(create.then_some(false)).map(Value::Bool),
                "autoTLS" => boolean(input, field)?.or(create.then_some(true)).map(Value::Bool),
                "encryption" => match text(input, field, 0)?.as_deref() {
                    None => create.then(|| Value::String(String::new())),
                    Some("none") => Some(Value::String(String::new())),
                    Some(value @ ("tls" | "ssl")) => Some(Value::String(value.into())),
                    Some(_) => return Err((field, "Value must be one of (none, ssl, tls)".into())),
                },
                "mailer" => text(input, field, 0)?
                    .filter(|value| create || value != "0")
                    .or_else(|| create.then(String::new))
                    .map(Value::String),
                "qos" | "expiry" => option_integer(input, field, create)?,
                "from" => {
                    let phone = create && matches!(kind, Kind::Telesign | Kind::Textmagic | Kind::Vonage);
                    let value = text(input, field, if phone { 0 } else { 256 })?.filter(|value| value != "0");
                    if phone && value.as_deref().is_some_and(|value| !valid_phone(value)) {
                        return Err((field, "Value must be a valid phone number".into()));
                    }
                    value.map(Value::String)
                }
                _ => email_option(kind, input, field, create)?.map(Value::String),
            };
            if let Some(value) = value {
                options.insert(field.into(), value);
            }
        }
        Ok(Self { name, enabled: boolean(input, "enabled")?, credentials, options })
    }

    pub(super) fn smtp_host(&self, kind: Kind) -> Option<&str> {
        (kind == Kind::Smtp).then(|| self.credentials.get("host").and_then(Value::as_str)).flatten()
    }

    pub(super) fn apply(
        &self,
        kind: Kind,
        provider: &mut Provider,
        credentials: &mut Map<String, Value>,
        create: bool,
    ) -> Result<(), ApplyError> {
        if let Some(name) = self.name.as_ref().filter(|name| create || *name != "0") {
            provider.name.clone_from(name);
        }
        if kind == Kind::Apns {
            promote_bundle(credentials);
        }
        if !self.credentials.is_empty() && matches!(kind, Kind::Fcm | Kind::Resend | Kind::Sendgrid) {
            credentials.clear();
        }
        credentials.extend(self.credentials.clone());
        if !self.options.is_empty() && matches!(kind, Kind::Telesign | Kind::Textmagic | Kind::Twilio | Kind::Vonage) {
            provider.options.clear();
        }
        provider.options.extend(self.options.clone());

        if let Some(enabled) = self.enabled {
            let ready = kind.ready(credentials, &provider.options, create);
            if enabled && !ready && !create {
                return Err(ApplyError::MissingCredentials);
            }
            if enabled && !create && kind == Kind::Fcm && self.credentials.is_empty() {
                service_account(&credentials["serviceAccountJSON"]).map_err(ApplyError::InvalidServiceAccount)?;
            }
            provider.enabled = enabled && ready;
        }
        Ok(())
    }
}

fn nonempty(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && text != "0")
}

pub(super) fn promote_bundle(credentials: &mut Map<String, Value>) {
    if credentials.get("bundle").is_some_and(|value| !value.is_null())
        && let Some(bundle) = credentials.remove("bundle")
    {
        credentials.insert("bundleId".into(), bundle);
    }
}

fn text(input: &Map<String, Value>, field: &'static str, maximum: usize) -> Result<Option<String>, Invalid> {
    let Some(value) = input.get(field).filter(|value| !value.is_null()) else { return Ok(None) };
    let value = value.as_str().ok_or_else(|| (field, "Value must be a valid string".into()))?;
    if maximum != 0 && value.chars().count() > maximum {
        return Err((field, format!("Value must be a valid string and no longer than {maximum} chars")));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

fn boolean(input: &Map<String, Value>, field: &'static str) -> Result<Option<bool>, Invalid> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::String(value)) if matches!(value.as_str(), "1" | "true") => Ok(Some(true)),
        Some(Value::String(value)) if matches!(value.as_str(), "0" | "false") => Ok(Some(false)),
        _ => Err((field, "Value must be a valid boolean".into())),
    }
}

fn option_integer(input: &Map<String, Value>, field: &'static str, create: bool) -> Result<Option<Value>, Invalid> {
    match input.get(field) {
        Some(Value::Null) => Ok(Some(Value::Null)),
        Some(value) => {
            let maximum = if field == "qos" { 1 } else { 604800 };
            let value = value.as_i64().or_else(|| value.as_str()?.parse().ok());
            let value = value
                .filter(|value| (0..=maximum).contains(value))
                .ok_or_else(|| (field, format!("Value must be an integer between 0 and {maximum}")))?;
            Ok(Some(value.into()))
        }
        None => Ok(create.then_some(Value::Null)),
    }
}

fn email_option(
    kind: Kind,
    input: &Map<String, Value>,
    field: &'static str,
    create: bool,
) -> Result<Option<String>, Invalid> {
    let email =
        field == "fromEmail" || field == "replyToEmail" && (create || matches!(kind, Kind::BirdEmail | Kind::Smtp));
    let value = text(input, field, if email { 0 } else { 128 })?;
    if email && value.as_deref().is_some_and(|value| valid_email(value).is_none()) {
        return Err((field, "Value must be a valid email address".into()));
    }
    Ok(if create { Some(value.unwrap_or_default()) } else { value.filter(|value| value != "0") })
}

fn service_account(value: &Value) -> Result<Value, String> {
    const DESCRIPTION: &str = "Value must be valid Google service account JSON for FCM";
    const REQUIRED: [(&str, &str); 5] = [
        ("type", "identifies the credentials as a Google service account"),
        ("project_id", "identifies the Firebase project receiving messages"),
        ("private_key", "signs the OAuth access-token request"),
        ("client_email", "identifies the service account used for authentication"),
        ("token_uri", "identifies the OAuth token endpoint"),
    ];
    const OPTIONAL: [&str; 6] = [
        "private_key_id",
        "client_id",
        "auth_uri",
        "auth_provider_x509_cert_url",
        "client_x509_cert_url",
        "universe_domain",
    ];
    const URLS: [&str; 4] = ["auth_uri", "token_uri", "auth_provider_x509_cert_url", "client_x509_cert_url"];

    let value = if let Some(text) = value.as_str() {
        serde_json::from_str(text).map_err(|_| DESCRIPTION)?
    } else {
        value.clone()
    };
    let fields = value.as_object().ok_or(DESCRIPTION)?;
    let field = |name| fields.get(name).and_then(Value::as_str);
    let non_empty =
        |name| field(name).is_some_and(|value| !value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0b']).is_empty());
    for (name, purpose) in REQUIRED {
        if !non_empty(name) {
            return Err(format!("FCM service account JSON must include a non-empty '{name}' field, which {purpose}."));
        }
    }
    for name in OPTIONAL {
        if fields.contains_key(name) && !non_empty(name) {
            return Err(format!("FCM service account JSON field '{name}' must be a non-empty string when provided."));
        }
    }
    if field("type") != Some("service_account") {
        return Err("FCM service account JSON field 'type' must be 'service_account'.".into());
    }
    if field("client_email").and_then(valid_email).is_none() {
        return Err("FCM service account JSON field 'client_email' must contain a valid email address.".into());
    }
    if !field("private_key").is_some_and(|key| {
        key.starts_with(concat!("-----", "BEGIN PRIVATE", " KEY-----"))
            && key.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0b']).ends_with(concat!(
                "-----",
                "END PRIVATE",
                " KEY-----"
            ))
    }) {
        return Err("FCM service account JSON field 'private_key' must contain a PEM-encoded private key.".into());
    }
    for name in URLS {
        if let Some(url) = fields.get(name).filter(|value| !value.is_null())
            && !url
                .as_str()
                .and_then(|url| worker::Url::parse(url).ok())
                .is_some_and(|url| url.scheme() == "https" && url.host_str().is_some())
        {
            return Err(format!("FCM service account JSON field '{name}' must contain a valid HTTPS URL."));
        }
    }
    Ok(value)
}
