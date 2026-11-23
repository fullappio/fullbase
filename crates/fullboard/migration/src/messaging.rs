use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
};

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
    let mut ids = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut memberships = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("messaging record {}: {reason}", index + 1);
        let record: Record =
            serde_json::from_str(&line).map_err(|_| invalid("invalid topic or subscriber document"))?;
        let (kind, document) = match &record.item {
            Item::Topic(topic) => ("topic", &topic.document),
            Item::Subscriber(subscriber) => ("subscriber", &subscriber.document),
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
        let group = if kind == "topic" { &mut topics } else { &mut subscribers };
        group.push(Prepared { project: record.project_id, sequence, created, id: document.id.clone(), sql });
    }
    for group in [&mut topics, &mut subscribers] {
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

fn integer(value: Option<i64>) -> String {
    value.map_or_else(|| "NULL".into(), |value| value.to_string())
}

fn identifier(value: &str) -> bool {
    value.len() <= 36
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
