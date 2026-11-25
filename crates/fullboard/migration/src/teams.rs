use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, nullable_number, timestamp},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    team: Team,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Team {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    name: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: Option<String>,
    #[serde(default)]
    prefs: Value,
    billing_plan: Option<String>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut teams = Vec::new();
    for (line, record) in input.lines().enumerate() {
        let record = record?;
        if record.trim().is_empty() {
            continue;
        }
        let problem = |text| format!("team record {}: {text}", line + 1);
        let Record { project_id, team } = serde_json::from_str(&record).map_err(|_| problem("invalid JSON"))?;
        if !identifier(&project_id)
            || !identifier(&team.id)
            || team.name.contains('\0')
            || !seen.insert((project_id.clone(), team.id.clone()))
        {
            return Err(problem("invalid or duplicate team identity").into());
        }
        let prefs = match team.prefs {
            Value::Null => Map::new(),
            Value::Array(data) if data.is_empty() => Map::new(),
            Value::Object(data) => data,
            _ => return Err(problem("team preferences must be an object").into()),
        };
        let sequence = parse_sequence(&team.sequence).map_err(|_| problem("invalid team sequence"))?;
        if sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(problem("team sequence must be positive").into());
        }
        let created = timestamp(&team.created_at).map_err(|_| problem("invalid team creation date"))?;
        let updated_at =
            team.updated_at.as_deref().filter(|value| !value.is_empty()).unwrap_or(&team.created_at).to_owned();
        timestamp(&updated_at).map_err(|_| problem("invalid team update date"))?;
        let prefs = serde_json::to_string(&prefs)?;
        let billing = team.billing_plan.as_deref().map_or_else(|| "NULL".to_owned(), literal);
        teams.push((project_id, sequence, created, team.id, team.name, team.created_at, updated_at, prefs, billing));
    }
    teams.sort_by(|a, b| (&a.0, a.1.is_none(), a.1, a.2, &a.3).cmp(&(&b.0, b.1.is_none(), b.1, b.2, &b.3)));
    for (project, sequence, _, id, name, created, updated, prefs, billing) in teams {
        let (project, id, name, created, updated, prefs) =
            (literal(&project), literal(&id), literal(&name), literal(&created), literal(&updated), literal(&prefs));
        let sequence = nullable_number(sequence);
        writeln!(
            output,
            "INSERT INTO platform_teams (project_id,id,name,prefs,created_at,updated_at,source_sequence,billing_plan)
             VALUES ({project},{id},{name},{prefs},{created},{updated},{sequence},{billing})
             ON CONFLICT(project_id,id) DO UPDATE SET name = excluded.name, prefs = excluded.prefs,
               created_at = excluded.created_at, updated_at = excluded.updated_at,
               source_sequence = coalesce(excluded.source_sequence, platform_teams.source_sequence),
               billing_plan = excluded.billing_plan;"
        )?;
    }
    output.flush()?;
    Ok(())
}

fn identifier(value: &str) -> bool {
    (1..=36).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
