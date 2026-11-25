use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};

use crate::{
    Result,
    projects::{literal, timestamp},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    database: Database,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Database {
    #[serde(rename = "$id")]
    id: String,
    name: String,
    #[serde(rename = "$sequence", skip_serializing)]
    sequence: Option<Sequence>,
    #[serde(default)]
    description: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    enabled: bool,
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Sequence {
    Integer(i64),
    Text(String),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Legacy,
    TablesDB,
    DocumentsDB,
    VectorsDB,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Provisioning,
    Ready,
    Failed,
}

impl Kind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::TablesDB => "tablesdb",
            Self::DocumentsDB => "documentsdb",
            Self::VectorsDB => "vectorsdb",
        }
    }
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut records = BTreeMap::new();
    for (number, line) in input.lines().enumerate() {
        let line = line?;
        let number = number + 1;
        if line.trim().is_empty() {
            continue;
        }
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("database record {number}: invalid JSON at column {}", error.column()))?;
        if !valid_id(&record.project_id) || !valid_id(&record.database.id) {
            return Err(format!("database record {number}: invalid project or database ID").into());
        }
        let key = (record.project_id, record.database.id.clone());
        let source_sequence = parse_sequence(&record.database.sequence)
            .map_err(|_| format!("database record {number}: invalid sequence"))?;
        if source_sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(format!("database record {number}: sequence must be positive").into());
        }
        timestamp(&record.database.created_at)
            .map_err(|_| format!("database record {number}: invalid creation timestamp"))?;
        timestamp(&record.database.updated_at)
            .map_err(|_| format!("database record {number}: invalid update timestamp"))?;
        if records.insert(key, (record.database, source_sequence)).is_some() {
            return Err(format!("database record {number}: duplicate database in project").into());
        }
    }

    for ((project, id), (item, source_sequence)) in records {
        let project = literal(&project);
        let id = literal(&id);
        let kind = item.kind.as_str();
        let response = literal(&serde_json::to_string(&item)?);
        let sequence = source_sequence.map_or_else(|| "NULL".to_owned(), |sequence| sequence.to_string());
        writeln!(
            output,
            "INSERT INTO platform_database_catalog (project_id, id, type, response, source_sequence) VALUES ({project}, {id}, '{kind}', {response}, {sequence}) ON CONFLICT(project_id, id) DO UPDATE SET type = excluded.type, response = excluded.response, source_sequence = coalesce(excluded.source_sequence, source_sequence), mutation_token = NULL;"
        )?;
    }
    output.flush()?;
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}

pub fn parse_sequence(sequence: &Option<Sequence>) -> std::result::Result<Option<i64>, std::num::ParseIntError> {
    match sequence {
        Some(Sequence::Integer(value)) => Ok(Some(*value)),
        Some(Sequence::Text(value)) => value.parse::<i64>().map(Some),
        None => Ok(None),
    }
}
