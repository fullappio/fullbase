use serde_json::{Map, Value};

use super::Provider;

const APNS_FIELDS: &[&str] = &["authKey", "authKeyId", "teamId", "bundleId"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Apns,
    Appwrite,
}

impl Kind {
    pub(super) fn resolve(path: &str) -> Option<Self> {
        match path {
            "apns" => Some(Self::Apns),
            "appwrite" => Some(Self::Appwrite),
            _ => None,
        }
    }

    pub(super) fn provider(self) -> &'static str {
        match self {
            Self::Apns => "apns",
            Self::Appwrite => "appwrite",
        }
    }

    pub(super) fn channel(self) -> &'static str {
        "push"
    }

    pub(super) fn enabled_by_default(self) -> bool {
        self == Self::Appwrite
    }

    pub(super) fn fields(self) -> Vec<&'static str> {
        let mut fields = vec!["providerId", "name", "enabled"];
        match self {
            Self::Apns => {
                fields.extend_from_slice(APNS_FIELDS);
                fields.push("sandbox");
            }
            Self::Appwrite => fields.extend(["qos", "expiry"]),
        }
        fields
    }
}

type Invalid = (&'static str, &'static str);

pub(super) struct Settings {
    name: Option<String>,
    enabled: Option<bool>,
    credentials: Map<String, Value>,
    options: Map<String, Value>,
}

impl Settings {
    pub(super) fn parse(kind: Kind, input: &Map<String, Value>, create: bool) -> Result<Self, Invalid> {
        let name = text(input, "name", 128)?;
        if create && name.is_none() {
            return Err(("name", "Value must be a valid string and at least 1 chars"));
        }
        let mut settings =
            Self { name, enabled: boolean(input, "enabled")?, credentials: Map::new(), options: Map::new() };
        match kind {
            Kind::Apns => {
                for &field in APNS_FIELDS {
                    if let Some(value) = text(input, field, 0)?.filter(|value| value != "0") {
                        settings.credentials.insert(field.into(), value.into());
                    }
                }
                if let Some(value) = boolean(input, "sandbox")?.or(create.then_some(false)) {
                    settings.options.insert("sandbox".into(), value.into());
                }
            }
            Kind::Appwrite => {
                for (field, maximum, description) in [
                    ("qos", 1, "Value must be an integer between 0 and 1"),
                    ("expiry", 604800, "Value must be an integer between 0 and 604800"),
                ] {
                    match input.get(field) {
                        Some(value) if !value.is_null() => {
                            let value = value.as_i64().or_else(|| value.as_str()?.parse().ok());
                            let Some(value) = value.filter(|value| (0..=maximum).contains(value)) else {
                                return Err((field, description));
                            };
                            settings.options.insert(field.into(), value.into());
                        }
                        Some(_) => {
                            settings.options.insert(field.into(), Value::Null);
                        }
                        None if create => {
                            settings.options.insert(field.into(), Value::Null);
                        }
                        None => (),
                    }
                }
            }
        }
        Ok(settings)
    }

    pub(super) fn apply(
        &self,
        kind: Kind,
        provider: &mut Provider,
        credentials: &mut Map<String, Value>,
        create: bool,
    ) -> bool {
        if let Some(name) = self.name.as_ref().filter(|name| create || *name != "0") {
            provider.name.clone_from(name);
        }
        if kind == Kind::Apns {
            promote_bundle(credentials);
        }
        credentials.extend(self.credentials.clone());
        provider.options.extend(self.options.clone());

        if let Some(enabled) = self.enabled {
            let ready = kind != Kind::Apns || APNS_FIELDS.iter().all(|key| credentials.contains_key(*key));
            if enabled && !ready && !create {
                return false;
            }
            provider.enabled = enabled && ready;
        }
        true
    }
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
    let description = if maximum == 128 {
        "Value must be a valid string and no longer than 128 chars"
    } else {
        "Value must be a valid string"
    };
    let value =
        value.as_str().filter(|value| maximum == 0 || value.chars().count() <= maximum).ok_or((field, description))?;
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

fn boolean(input: &Map<String, Value>, field: &'static str) -> Result<Option<bool>, Invalid> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::String(value)) if matches!(value.as_str(), "1" | "true") => Ok(Some(true)),
        Some(Value::String(value)) if matches!(value.as_str(), "0" | "false") => Ok(Some(false)),
        _ => Err((field, "Value must be a valid boolean")),
    }
}
