use serde_json::{Map, Value, json};
use worker::Date;

use crate::{account::authenticate::valid_email, databases::valid_id};

const COMMON: &[&str] = &["messageId", "topics[]", "users[]", "targets[]", "draft", "scheduledAt"];
const EMAIL: &[&str] =
    &["subject", "content", "html", "cc[]", "bcc[]", "attachments[]", "emails[]", "replyToEmail", "replyToName"];
const PUSH: &[&str] = &[
    "title",
    "body",
    "data",
    "action",
    "image",
    "icon",
    "sound",
    "color",
    "tag",
    "badge",
    "contentAvailable",
    "critical",
    "priority",
    "channelId",
    "mutableContent",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channel {
    Email,
    Sms,
    Push,
}

impl Channel {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "email" => Some(Self::Email),
            "sms" => Some(Self::Sms),
            "push" => Some(Self::Push),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Sms => "sms",
            Self::Push => "push",
        }
    }

    pub(super) fn fields(self) -> Vec<&'static str> {
        COMMON
            .iter()
            .copied()
            .chain(
                match self {
                    Self::Email => EMAIL,
                    Self::Sms => &["content"],
                    Self::Push => PUSH,
                }
                .iter()
                .copied(),
            )
            .collect()
    }
}

type Invalid = (&'static str, &'static str);
type Parsed<T> = Result<T, Invalid>;

pub(super) struct Input {
    pub(super) draft: Option<bool>,
    pub(super) scheduled: Option<(String, i64)>,
    pub(super) recipients: Map<String, Value>,
    pub(super) data: Map<String, Value>,
    pub(super) image: Option<(String, String)>,
}

impl Input {
    pub(super) fn parse(fields: &Map<String, Value>, channel: Channel, create: bool) -> Parsed<Self> {
        let scheduled = match fields.get("scheduledAt").filter(|value| !value.is_null()) {
            None => None,
            Some(value) => {
                let invalid = ("scheduledAt", "Value must be a valid date in the future");
                let text = value.as_str().ok_or(invalid)?;
                let timestamp = chrono::DateTime::parse_from_rfc3339(text).map_err(|_| invalid)?.timestamp_millis();
                if timestamp <= Date::now().as_millis() as i64 {
                    return Err(invalid);
                }
                Some((text.to_owned(), timestamp))
            }
        };
        let mut recipients = Map::new();
        for field in ["topics", "users", "targets"] {
            let values = list(fields, field, |value| value.as_str().is_some_and(valid_id))?;
            if let Some(values) = values {
                recipients.insert(field.into(), values.clone());
            }
        }
        let mut data = Map::new();
        let image = if channel == Channel::Push {
            let mut value = push(fields, create)?;
            data.append(&mut value);
            fields
                .get("image")
                .filter(|value| !value.is_null())
                .map(|value| compound(value).ok_or(("image", "Value must contain bucket and file IDs")))
                .transpose()?
        } else {
            if channel == Channel::Email {
                data = email(fields, create)?;
            }
            if let Some(content) = text(fields, "content", 64_230, create, false)? {
                data.insert("content".into(), content.into());
            }
            None
        };
        Ok(Self { draft: boolean(fields, "draft")?, scheduled, recipients, data, image })
    }
}

fn email(fields: &Map<String, Value>, create: bool) -> Parsed<Map<String, Value>> {
    let mut data = Map::new();
    for (field, maximum, required) in
        [("subject", 998, create), ("replyToName", 128, false), ("replyToEmail", 0, false)]
    {
        let value = text(fields, field, maximum, required, field != "subject")?;
        if field == "replyToEmail"
            && value.as_ref().is_some_and(|value| !value.is_empty() && valid_email(value).is_none())
        {
            return Err((field, "Value must be a valid email address"));
        }
        if let Some(value) = value.or_else(|| (create && !required).then(String::new)) {
            data.insert(field.into(), value.into());
        }
    }
    if let Some(value) = boolean(fields, "html")?.or(create.then_some(false)) {
        data.insert("html".into(), value.into());
    }
    for field in ["cc", "bcc", "emails", "attachments"] {
        let valid = |value: &Value| match field {
            "attachments" => compound(value).is_some(),
            "emails" => value.as_str().and_then(valid_email).is_some(),
            _ => value.as_str().is_some_and(valid_id),
        };
        let values = list(fields, field, valid)?.cloned().or_else(|| create.then(|| json!([])));
        if let Some(mut values) = values {
            if field == "attachments" {
                for value in values.as_array_mut().expect("list validated") {
                    let (bucket, file) = compound(value).expect("compound file identifier validated");
                    *value = json!({"bucketId": bucket, "fileId": file});
                }
            }
            data.insert(field.into(), values);
        }
    }
    Ok(data)
}

fn push(fields: &Map<String, Value>, create: bool) -> Parsed<Map<String, Value>> {
    let mut data = Map::new();
    for field in ["title", "body", "action", "icon", "sound", "color", "tag", "channelId"] {
        let maximum = if field == "body" { 64_230 } else { 256 };
        if let Some(value) = text(fields, field, maximum, false, field == "channelId")?
            && (!create || (!value.is_empty() && value != "0"))
        {
            data.insert(field.into(), value.into());
        }
    }
    for field in ["contentAvailable", "critical", "mutableContent"] {
        if let Some(value) = boolean(fields, field)?.filter(|value| !create || *value) {
            data.insert(field.into(), value.into());
        }
    }
    if let Some(value) = text(fields, "priority", 0, false, false)?.or_else(|| create.then(|| "high".into())) {
        if !matches!(value.as_str(), "normal" | "high") {
            return Err(("priority", "Value must be one of (normal, high)"));
        }
        data.insert("priority".into(), value.into());
    }
    if let Some(value) = fields.get("badge").filter(|value| !value.is_null()) {
        let number = value.as_i64().or_else(|| value.as_str()?.parse().ok());
        let value = number.ok_or(("badge", "Value must be a valid integer"))?;
        if !create || value >= 0 {
            data.insert("badge".into(), value.into());
        }
    }
    if let Some(value) = fields.get("data").filter(|value| !value.is_null()) {
        let value: Value = if let Some(text) = value.as_str() {
            serde_json::from_str(text).map_err(|_| ("data", "Value must be a valid JSON object"))?
        } else {
            value.clone()
        };
        let empty = value.as_object().is_some_and(Map::is_empty) || value.as_array().is_some_and(Vec::is_empty);
        if !value.is_object() && !empty {
            return Err(("data", "Value must be a valid JSON object"));
        }
        if !create || !empty {
            data.insert("data".into(), if empty { json!([]) } else { value });
        }
    }
    Ok(data)
}

fn list<'a>(
    fields: &'a Map<String, Value>,
    field: &'static str,
    valid: impl Fn(&Value) -> bool,
) -> Parsed<Option<&'a Value>> {
    let Some(value) = fields.get(field).filter(|value| !value.is_null()) else { return Ok(None) };
    if value.as_array().is_some_and(|items| items.iter().all(valid)) {
        Ok(Some(value))
    } else {
        Err((field, "Value must be a valid array"))
    }
}

fn text(
    fields: &Map<String, Value>,
    field: &'static str,
    maximum: usize,
    required: bool,
    allow_empty: bool,
) -> Parsed<Option<String>> {
    match fields.get(field).filter(|value| !value.is_null()) {
        Some(value) => value
            .as_str()
            .filter(|value| (allow_empty || !value.is_empty()) && (maximum == 0 || value.chars().count() <= maximum))
            .map(|value| Some(value.to_owned()))
            .ok_or((field, "Value must be a valid string")),
        None if required => Err((field, "Value must be a valid string")),
        None => Ok(None),
    }
}

fn boolean(fields: &Map<String, Value>, field: &'static str) -> Parsed<Option<bool>> {
    match fields.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::String(value)) if matches!(value.as_str(), "true" | "1") => Ok(Some(true)),
        Some(Value::String(value)) if matches!(value.as_str(), "false" | "0") => Ok(Some(false)),
        _ => Err((field, "Value must be a valid boolean")),
    }
}

fn compound(value: &Value) -> Option<(String, String)> {
    let mut parts = value.as_str()?.split(':');
    let bucket = parts.next().filter(|id| valid_id(id))?;
    let file = parts.next().filter(|id| valid_id(id))?;
    parts.all(valid_id).then(|| (bucket.into(), file.into()))
}
