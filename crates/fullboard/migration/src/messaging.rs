mod message;
mod push_ledger;

use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
    users::secrets::{decoded_text, seal},
};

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
    PushLedger(PushLedger),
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
    updated_at: String,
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
    enabled: bool,
    #[serde(default)]
    credentials: Value,
    #[serde(default)]
    options: Value,
}

struct Prepared {
    project: String,
    sequence: Option<i64>,
    created: i64,
    id: String,
    sql: String,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut topics = Vec::new();
    let mut subscribers = Vec::new();
    let mut providers = Vec::new();
    let mut messages = Vec::new();
    let mut ledger = Vec::new();
    let mut ids = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut memberships = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("messaging record {}: {reason}", index + 1);
        let record: Record = serde_json::from_str(&line).map_err(|_| invalid("invalid messaging document"))?;
        let (kind, document) = match &record.item {
            Item::Topic(topic) => ("topic", &topic.document),
            Item::Subscriber(subscriber) => ("subscriber", &subscriber.document),
            Item::Provider(provider) => ("provider", &provider.document),
            Item::Message(message) => ("message", &message.document),
            Item::PushLedger(entry) => ("pushLedger", &entry.document),
        };
        let project = &record.project_id;
        if !identifier(project)
            || !identifier(&document.id)
            || !ids.insert((kind, project.clone(), document.id.clone()))
        {
            return Err(invalid("invalid or duplicate document ID").into());
        }
        let sequence = parse_sequence(&document.sequence).map_err(|_| invalid("invalid sequence"))?;
        if sequence.is_some_and(|value| value <= 0 || !sequences.insert((kind, project.clone(), value))) {
            return Err(invalid("sequence must be positive and unique within its project and collection").into());
        }
        let created = timestamp(&document.created_at).map_err(|_| invalid("invalid creation date"))?;
        timestamp(&document.updated_at).map_err(|_| invalid("invalid update date"))?;
        let quoted_project = literal(project);
        let id = literal(&document.id);
        let created_at = literal(&document.created_at);
        let updated_at = literal(&document.updated_at);
        let sql_sequence = integer(sequence);
        let sql = match &record.item {
            Item::Topic(topic) => {
                if topic.name.is_empty()
                    || topic.name.chars().count() > 128
                    || topic.description.as_ref().is_some_and(|text| text.chars().count() > 1024)
                    || topic.qos.is_some_and(|value| !(0..=1).contains(&value))
                    || topic.expiry.is_some_and(|value| !(0..=604800).contains(&value))
                    || topic.delivery_sequence < 0
                {
                    return Err(invalid("topic fields are outside their supported range").into());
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
                format!(
                    "INSERT INTO platform_messaging_topics (project_id,id,sequence,name,description,subscribe,qos,expiry,delivery_sequence,created_at,updated_at) VALUES
                    ({quoted_project},{id},{sql_sequence},{name},{description},{roles},{qos},{expiry},{tail},{created_at},{updated_at})
                    ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,sequence),name=excluded.name,
                      description=excluded.description,subscribe=excluded.subscribe,qos=excluded.qos,expiry=excluded.expiry,
                      delivery_sequence=excluded.delivery_sequence,created_at=excluded.created_at,updated_at=excluded.updated_at;"
                )
            }
            Item::Provider(provider) => {
                provider.sql(project, sequence).map_err(|error| format!("messaging record {}: {error}", index + 1))?
            }
            Item::Message(message) => {
                message.sql(project, sequence).map_err(|error| format!("messaging record {}: {error}", index + 1))?
            }
            Item::PushLedger(entry) => entry
                .sql(project, sequence, created)
                .map_err(|error| format!("messaging record {}: {error}", index + 1))?,
            Item::Subscriber(subscriber) => {
                if ![&subscriber.topic_id, &subscriber.target_id, &subscriber.user_id].iter().all(|id| identifier(id))
                    || !matches!(subscriber.provider_type.as_str(), "email" | "sms" | "push")
                    || !memberships.insert((project.clone(), subscriber.topic_id.clone(), subscriber.target_id.clone()))
                {
                    return Err(invalid("invalid or duplicate topic and target binding").into());
                }
                let topic = literal(&subscriber.topic_id);
                let target = literal(&subscriber.target_id);
                let user = literal(&subscriber.user_id);
                let provider = literal(&subscriber.provider_type);
                format!(
                    "INSERT INTO platform_messaging_subscribers (project_id,id,sequence,topic_id,target_id,user_id,provider_type,created_at,updated_at) VALUES
                    ({quoted_project},{id},{sql_sequence},{topic},{target},{user},{provider},{created_at},{updated_at})
                    ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,sequence),
                      topic_id=excluded.topic_id,target_id=excluded.target_id,user_id=excluded.user_id,
                      provider_type=excluded.provider_type,created_at=excluded.created_at,updated_at=excluded.updated_at;"
                )
            }
        };
        if sql.len() > 100_000 {
            return Err(invalid("SQL statement exceeds 100000 bytes after escaping").into());
        }
        let group = match kind {
            "provider" => &mut providers,
            "topic" => &mut topics,
            "message" => &mut messages,
            "pushLedger" => &mut ledger,
            _ => &mut subscribers,
        };
        group.push(Prepared { project: record.project_id, sequence, created, id: document.id.clone(), sql });
    }
    for group in [&mut providers, &mut topics, &mut subscribers, &mut messages, &mut ledger] {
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
            writeln!(output, "{}", record.sql)?;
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
        let credentials = if self.credentials.get("version").is_some() && self.credentials.get("data").is_some()
            || self.credentials.as_str().is_some()
        {
            let opened =
                decoded_text(&self.credentials).map_err(|_| "could not open messaging provider credentials")?;
            serde_json::from_str::<Value>(&opened).map_err(|_| "messaging provider credentials are not valid JSON")?
        } else {
            self.credentials.clone()
        };
        let credentials = object(credentials)?;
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
            literal(&self.document.updated_at),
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
}

fn object(value: Value) -> Result<Value> {
    match value {
        Value::Object(_) => Ok(value),
        Value::Null => Ok(serde_json::json!({})),
        Value::Array(items) if items.is_empty() => Ok(serde_json::json!({})),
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
