mod delivery_plan;
mod message;
mod push_ledger;

use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    io::{BufRead, Write},
};
use utopia_auth::secrets::{Sealed, associated_data};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
    users::secrets::{decoded_text, seal},
};

use delivery_plan::DeliveryPlan;
use message::Message;
use push_ledger::PushLedger;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    #[serde(flatten)]
    item: Item,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Item {
    Topic(Topic),
    Subscriber(Subscriber),
    Provider(Provider),
    Message(Message),
    DeliveryPlan(DeliveryPlan),
    PushLedger(PushLedger),
    Target(Value),
    MessageTarget(Value),
}

#[derive(Deserialize)]
struct Document {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: Option<String>,
}

impl Document {
    fn updated_at(&self) -> &str {
        self.updated_at.as_deref().unwrap_or(&self.created_at)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Topic {
    #[serde(flatten)]
    document: Document,
    name: String,
    description: Option<String>,
    subscribe: Option<Vec<String>>,
    qos: Option<i64>,
    expiry: Option<i64>,
    #[serde(default, rename = "sequence")]
    delivery_sequence: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscriber {
    #[serde(flatten)]
    document: Document,
    topic_id: String,
    target_id: String,
    user_id: String,
    provider_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    #[serde(flatten)]
    document: Document,
    provider: String,
    name: String,
    #[serde(rename = "type")]
    channel: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default)]
    credentials: Value,
    #[serde(default)]
    options: Value,
}

fn enabled() -> bool {
    true
}

struct Prepared {
    project: String,
    sequence: Option<i64>,
    created: i64,
    id: String,
    statements: Vec<String>,
}

fn record_error(index: usize, reason: impl std::fmt::Display) -> String {
    format!("messaging record {}: {reason}", index + 1)
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut topics = Vec::new();
    let mut subscribers = Vec::new();
    let mut providers = Vec::new();
    let mut messages = Vec::new();
    let mut plans = Vec::new();
    let mut ledger = Vec::new();
    let mut ids = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut memberships = BTreeSet::new();
    let mut plan_keys = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Record = serde_json::from_str(&line).map_err(|_| record_error(index, "invalid messaging document"))?;
        let project = &record.project_id;
        if !identifier(project) {
            return Err(record_error(index, "invalid project ID").into());
        }
        let mut document_keys = |kind: &'static str, document: &Document| -> Result<(Option<i64>, i64)> {
            if !identifier(&document.id) || !ids.insert((kind, project.clone(), document.id.clone())) {
                return Err(record_error(index, "invalid or duplicate document ID").into());
            }
            let sequence = parse_sequence(&document.sequence).map_err(|_| record_error(index, "invalid sequence"))?;
            if sequence.is_some_and(|value| value <= 0 || !sequences.insert((kind, project.clone(), value))) {
                return Err(record_error(index, "sequence must be positive and unique within its project and collection").into());
            }
            let created = timestamp(&document.created_at).map_err(|_| record_error(index, "invalid creation date"))?;
            timestamp(document.updated_at()).map_err(|_| record_error(index, "invalid update date"))?;
            Ok((sequence, created))
        };
        let (kind, id, sequence, created) = match &record.item {
            Item::Topic(topic) => {
                let (sequence, created) = document_keys("topic", &topic.document)?;
                ("topic", topic.document.id.clone(), sequence, created)
            }
            Item::Subscriber(subscriber) => {
                let (sequence, created) = document_keys("subscriber", &subscriber.document)?;
                ("subscriber", subscriber.document.id.clone(), sequence, created)
            }
            Item::Provider(provider) => {
                let (sequence, created) = document_keys("provider", &provider.document)?;
                ("provider", provider.document.id.clone(), sequence, created)
            }
            Item::Message(message) => {
                let (sequence, created) = document_keys("message", &message.document)?;
                ("message", message.document.id.clone(), sequence, created)
            }
            Item::PushLedger(entry) => {
                let (sequence, created) = document_keys("pushLedger", &entry.document)?;
                ("pushLedger", entry.document.id.clone(), sequence, created)
            }
            Item::DeliveryPlan(plan) => {
                let sequence = plan.sequence().map_err(|error| record_error(index, &format!("invalid delivery plan: {error}")))?;
                if !identifier(&plan.message_id)
                    || !plan_keys.insert((project.clone(), plan.message_id.clone(), sequence))
                {
                    return Err(record_error(index, "invalid or duplicate delivery plan identity").into());
                }
                let touched = plan.touched().map_err(|error| record_error(index, &format!("invalid delivery plan: {error}")))?;
                ("deliveryPlan", plan.message_id.clone(), Some(sequence), touched)
            }
            Item::Target(_) => {
                return Err(record_error(index, 
                    "target documents are carried inside their user; run users-sql before messaging-sql",
                )
                .into());
            }
            Item::MessageTarget(_) => {
                return Err(record_error(index, "message targets are the targets array of a message record").into());
            }
        };
        let statements = match &record.item {
            Item::Topic(topic) => {
                if topic.name.is_empty()
                    || topic.name.chars().count() > 128
                    || topic.description.as_ref().is_some_and(|text| text.chars().count() > 1024)
                    || topic.qos.is_some_and(|value| !(0..=1).contains(&value))
                    || topic.expiry.is_some_and(|value| !(0..=604800).contains(&value))
                    || topic.delivery_sequence < 0
                {
                    return Err(record_error(index, "topic fields are outside their supported range").into());
                }
                let name = literal(&topic.name);
                let description = literal(topic.description.as_deref().unwrap_or_default());
                let roles = topic
                    .subscribe
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?
                    .unwrap_or_else(|| "[\"users\"]".into());
                let roles = literal(&roles);
                let qos = integer(topic.qos);
                let expiry = integer(topic.expiry);
                let tail = topic.delivery_sequence;
                vec![format!(
                    "INSERT INTO platform_messaging_topics (project_id,id,sequence,name,description,subscribe,qos,expiry,delivery_sequence,created_at,updated_at) VALUES
                    ({project},{id},{sequence},{name},{description},{roles},{qos},{expiry},{tail},{created},{updated})
                    ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,sequence),name=excluded.name,
                      description=excluded.description,subscribe=excluded.subscribe,qos=excluded.qos,expiry=excluded.expiry,
                      delivery_sequence=excluded.delivery_sequence,created_at=excluded.created_at,updated_at=excluded.updated_at;",
                    project = literal(project),
                    id = literal(&topic.document.id),
                    sequence = integer(sequence),
                    created = literal(&topic.document.created_at),
                    updated = literal(topic.document.updated_at()),
                )]
            }
            Item::Provider(provider) => vec![
                provider.sql(project, sequence).map_err(|error| format!("messaging record {}: {error}", index + 1))?,
            ],
            Item::Message(message) => vec![
                message.sql(project, sequence).map_err(|error| format!("messaging record {}: {error}", index + 1))?,
            ],
            Item::DeliveryPlan(plan) => {
                plan.sql(project).map_err(|error| format!("messaging record {}: {error}", index + 1))?
            }
            Item::PushLedger(entry) => vec![
                entry
                    .sql(project, sequence, created)
                    .map_err(|error| format!("messaging record {}: {error}", index + 1))?,
            ],
            Item::Subscriber(subscriber) => {
                if ![&subscriber.topic_id, &subscriber.target_id, &subscriber.user_id].iter().all(|id| identifier(id))
                    || !matches!(subscriber.provider_type.as_str(), "email" | "sms" | "push")
                    || !memberships.insert((project.clone(), subscriber.topic_id.clone(), subscriber.target_id.clone()))
                {
                    return Err(record_error(index, "invalid or duplicate topic and target binding").into());
                }
                vec![format!(
                    "INSERT INTO platform_messaging_subscribers (project_id,id,sequence,topic_id,target_id,user_id,provider_type,created_at,updated_at) VALUES
                    ({project},{id},{sequence},{topic},{target},{user},{provider},{created},{updated})
                    ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,sequence),
                      topic_id=excluded.topic_id,target_id=excluded.target_id,user_id=excluded.user_id,
                      provider_type=excluded.provider_type,created_at=excluded.created_at,updated_at=excluded.updated_at;",
                    project = literal(project),
                    id = literal(&subscriber.document.id),
                    sequence = integer(sequence),
                    topic = literal(&subscriber.topic_id),
                    target = literal(&subscriber.target_id),
                    user = literal(&subscriber.user_id),
                    provider = literal(&subscriber.provider_type),
                    created = literal(&subscriber.document.created_at),
                    updated = literal(subscriber.document.updated_at()),
                )]
            }
            Item::Target(_) | Item::MessageTarget(_) => unreachable!(),
        };
        for statement in &statements {
            if statement.len() > 100_000 {
                return Err(record_error(index, "SQL statement exceeds 100000 bytes after escaping").into());
            }
        }
        let group = match kind {
            "provider" => &mut providers,
            "topic" => &mut topics,
            "message" => &mut messages,
            "deliveryPlan" => &mut plans,
            "pushLedger" => &mut ledger,
            _ => &mut subscribers,
        };
        group.push(Prepared { project: record.project_id, sequence, created, id, statements });
    }
    for group in [&mut providers, &mut topics, &mut subscribers, &mut messages, &mut plans, &mut ledger] {
        group.sort_by(|a, b| {
            (&a.project, a.sequence.is_none(), a.sequence, a.created, &a.id).cmp(&(
                &b.project,
                b.sequence.is_none(),
                b.sequence,
                b.created,
                &b.id,
            ))
        });
        for record in group {
            for statement in &record.statements {
                writeln!(output, "{statement}")?;
            }
        }
    }
    output.flush()?;
    Ok(())
}

impl Provider {
    fn sql(&self, project: &str, sequence: Option<i64>) -> Result<String> {
        let sequence = sequence.ok_or("provider sequence is required for delivery ordering")?;
        if !identifier(&self.provider)
            || self.name.is_empty()
            || self.name.chars().count() > 128
            || !matches!(self.channel.as_str(), "email" | "sms" | "push")
        {
            return Err("invalid messaging provider metadata".into());
        }
        let expected = match self.provider.as_str() {
            "bird" => None,
            provider => Some(provider_channel(provider).ok_or("unknown messaging provider")?),
        };
        if expected.is_some_and(|channel| channel != self.channel)
            || (self.provider == "bird" && !matches!(self.channel.as_str(), "email" | "sms"))
        {
            return Err("messaging provider channel does not match its provider type".into());
        }
        let credentials = self.credentials(project)?;
        let options = object(self.options.clone())?;
        let bundle = if self.provider == "apns" {
            credentials["bundle"]
                .as_str()
                .or_else(|| credentials["bundleId"].as_str())
                .filter(|value| !value.is_empty())
                .map_or_else(|| "NULL".into(), literal)
        } else {
            "NULL".into()
        };
        let sandbox = u8::from(options["sandbox"] == true || options["sandbox"] == 1);
        let sealed = if credentials.as_object().is_some_and(|fields| fields.is_empty()) {
            "NULL".into()
        } else {
            literal(&seal(project, "", "messaging-provider", &self.document.id, &credentials.to_string())?)
        };
        let (project, id, provider, channel, name, created, updated, options) = (
            literal(project),
            literal(&self.document.id),
            literal(&self.provider),
            literal(&self.channel),
            literal(&self.name),
            literal(&self.document.created_at),
            literal(self.document.updated_at()),
            literal(&options.to_string()),
        );
        let enabled = u8::from(self.enabled);
        Ok(format!(
            "INSERT INTO platform_messaging_provider_catalog
              (project_id,id,sequence,provider,channel,name,created_at,updated_at,enabled,options,sealed_credentials,apns_bundle,sandbox)
             VALUES ({project},{id},{sequence},{provider},{channel},{name},{created},{updated},{enabled},{options},{sealed},{bundle},{sandbox})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,provider=excluded.provider,channel=excluded.channel,
               name=excluded.name,created_at=excluded.created_at,updated_at=excluded.updated_at,enabled=excluded.enabled,
               options=excluded.options,sealed_credentials=excluded.sealed_credentials,apns_bundle=excluded.apns_bundle,sandbox=excluded.sandbox;"
        ))
    }

    fn credentials(&self, project: &str) -> Result<Value> {
        let value = match &self.credentials {
            Value::Null => return Ok(json!({})),
            Value::String(raw) if raw.trim().is_empty() => return Ok(json!({})),
            Value::String(raw) => {
                serde_json::from_str::<Value>(raw).map_err(|_| "messaging provider credentials are not valid JSON")?
            }
            Value::Array(items) if items.is_empty() => return Ok(json!({})),
            value @ Value::Object(_) => value.clone(),
            _ => return Err("messaging provider credentials must be an object or an encrypted envelope".into()),
        };
        let value = object(value)?;
        let fields = value.as_object().expect("provider credentials are an object");
        if fields.contains_key("method") {
            let opened = decoded_text(&value).map_err(|_| "could not open messaging provider credentials")?;
            return serde_json::from_str::<Value>(&opened)
                .map_err(|_| "messaging provider credentials are not valid JSON".into());
        }
        if fields.contains_key("nonce") && fields.contains_key("data") {
            return open_platform_envelope(project, &self.document.id, &value);
        }
        Ok(value)
    }
}

fn provider_channel(provider: &str) -> Option<&'static str> {
    match provider {
        "apns" | "appwrite" | "fcm" => Some("push"),
        "mailgun" | "resend" | "sendgrid" | "ses" | "smtp" => Some("email"),
        "msg91" | "telesign" | "textmagic" | "twilio" | "vonage" => Some("sms"),
        _ => None,
    }
}

fn open_platform_envelope(project: &str, id: &str, value: &Value) -> Result<Value> {
    let envelope: Sealed = serde_json::from_value(value.clone()).map_err(|_| "invalid platform sealed envelope")?;
    let key = env::var(format!("_APP_OPENSSL_KEY_V{}", envelope.version))
        .map_err(|_| format!("missing platform encryption key version {}", envelope.version))?;
    if key.is_empty() {
        return Err("a configured instance key is required for provider credentials".into());
    }
    let context = associated_data(project, "", "messaging-provider", id);
    let opened = envelope.open(&key, &context).ok_or("could not open provider credentials with their platform key")?;
    let opened = String::from_utf8(opened.to_vec()).map_err(|_| "invalid provider credential encoding")?;
    serde_json::from_str(&opened).map_err(|_| "messaging provider credentials are not valid JSON".into())
}

fn object(value: Value) -> Result<Value> {
    match value {
        Value::Object(_) => Ok(value),
        Value::Null => Ok(json!({})),
        Value::Array(items) if items.is_empty() => Ok(json!({})),
        _ => Err("provider settings must be objects".into()),
    }
}

fn integer(value: Option<i64>) -> String {
    value.map_or_else(|| "NULL".into(), |value| value.to_string())
}

fn identifier(value: &str) -> bool {
    value.len() <= 36
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
