//! Bounded console-notification producer.
//!
//! The reference notifications worker turns project events into console
//! notifications. The local worker already records those events in
//! `platform_outbox` (deployment builds, team invitations, transfers, console
//! sign-ins, and any backup or usage-threshold event a producer writes) and in
//! `platform_monitor_alerts` (monitor firing and resolution). This module
//! materialises the matching `platform_notifications` rows for the project's
//! confirmed console members.
//!
//! The producer is incremental and bounded: a durable cursor in
//! `platform_worker_jobs` (`notifications.outbox`, `notifications.alerts`)
//! resumes after the last processed row, and one call handles at most
//! [`BATCH`] source events with at most [`RECIPIENTS`] recipients each. The
//! notification id and `message_id` are derived from a deterministic
//! deduplication key, and every insert is `ON CONFLICT DO NOTHING`, so a
//! replayed outbox row, an overlapping cursor or a concurrent request can
//! never insert the same notification twice.
//!
//! Only display-safe event fields are copied. Deployment build logs, probe
//! request bodies, transfer secrets and alert dimensions never reach a
//! notification.

use md5::{Digest, Md5};
use serde::Deserialize;
use worker::{
    Date, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, databases::valid_id};

/// The tenant every console notification is filed under.
const TENANT: &str = "console";
const OUTBOX_CURSOR: &str = "notifications.outbox";
const ALERT_CURSOR: &str = "notifications.alerts";
const BATCH: usize = 32;
const RECIPIENTS: usize = 100;
/// The outbox is a high-volume journal. A run inspects at most this many ids,
/// so an install whose outbox has millions of unrelated events still answers
/// in bounded time; the cursor skips an empty window without a full scan.
const OUTBOX_WINDOW: i64 = 16_384;
const TEXT_LIMIT: usize = 512;

const INSERT_NOTICE: &str = "INSERT INTO platform_notifications(
    project_id,target_project_id,target_project_sequence,id,message_id,recipient_hash,type,channel,
    resource_type,resource_id,resource_internal_id,parent_resource_type,parent_resource_id,
    parent_resource_internal_id,team_id,team_internal_id,title,body,read,permissions,created_at,updated_at
  ) VALUES (
    'console',?1,?2,?3,?4,?5,?6,'console','users',?7,?8,'projects',?1,?2,?9,?10,?11,?12,0,?13,?14,?14
  ) ON CONFLICT DO NOTHING";

/// Produce the notifications recorded since the last call. Returns the number
/// of rows attempted; the dedupe key makes that an upper bound, not a claim
/// that every row was new.
pub(super) async fn drain(db: &D1Database) -> Result<usize> {
    Ok(drain_outbox(db).await? + drain_alerts(db).await?)
}

#[derive(Deserialize)]
struct OutboxRow {
    id: i64,
    project_id: String,
    actor_id: String,
    event: String,
    audit_event: String,
    created_at: String,
    payload_id: Option<String>,
    status: Option<String>,
    resource_id: Option<String>,
    resource_type: Option<String>,
    user_id: Option<String>,
    team_id: Option<String>,
    team_name: Option<String>,
    confirm: Option<i64>,
    transfer_project: Option<String>,
    metric: Option<String>,
    period: Option<String>,
    threshold: Option<f64>,
    value: Option<f64>,
}

enum Event {
    Deployment {
        project: String,
        deployment: String,
        resource_type: String,
        resource_id: String,
        status: String,
        at: String,
    },
    Backup {
        project: String,
        backup: String,
        status: String,
        at: String,
    },
    Usage {
        project: String,
        metric: String,
        period: String,
        threshold: Option<f64>,
        value: Option<f64>,
        at: String,
    },
    Invitation {
        membership: String,
        user: String,
        team_name: String,
        at: String,
    },
    Transfer {
        project: String,
        team: String,
        at: String,
        claimed: bool,
    },
    Security {
        user: String,
        session: String,
        at: String,
    },
}

async fn drain_outbox(db: &D1Database) -> Result<usize> {
    let previous = cursor(db, OUTBOX_CURSOR).await?;
    let floor = previous.parse::<i64>().unwrap_or_default();
    let highest = db
        .prepare("SELECT coalesce(max(id),0) AS highest FROM platform_outbox")
        .first::<i64>(Some("highest"))
        .await?
        .unwrap_or_default();
    let ceiling = floor.saturating_add(OUTBOX_WINDOW).min(highest);
    if ceiling <= floor {
        return Ok(0);
    }
    let rows = db
        .prepare(
            "SELECT id,project_id,actor_id,event,audit_event,created_at,
                    json_extract(payload,'$.\"$id\"') AS payload_id,
                    json_extract(payload,'$.status') AS status,
                    json_extract(payload,'$.resourceId') AS resource_id,
                    json_extract(payload,'$.resourceType') AS resource_type,
                    json_extract(payload,'$.userId') AS user_id,
                    json_extract(payload,'$.teamId') AS team_id,
                    json_extract(payload,'$.teamName') AS team_name,
                    CAST(json_extract(payload,'$.confirm') AS INTEGER) AS confirm,
                    json_extract(payload,'$.projectId') AS transfer_project,
                    json_extract(payload,'$.metric') AS metric,
                    json_extract(payload,'$.period') AS period,
                    CAST(json_extract(payload,'$.threshold') AS REAL) AS threshold,
                    CAST(json_extract(payload,'$.value') AS REAL) AS value
             FROM platform_outbox
             WHERE id>?1 AND id<=?2 AND realtime_only=0 AND project_id<>''
               AND (audit_event IN ('deployment.update','membership.create','transfer.create','transfer.update',
                                    'session.create')
                    OR substr(audit_event,1,7)='backup.' OR substr(audit_event,1,6)='usage.')
             ORDER BY id LIMIT ?3",
        )
        .bind_refs([&D1Type::Real(floor as f64), &D1Type::Real(ceiling as f64), &D1Type::Integer(BATCH as i32)])?
        .all()
        .await?
        .results::<OutboxRow>()?;

    // A short page means the window was scanned completely, so its tail holds
    // nothing relevant and the cursor can step to the window end. A full page
    // stops at the last processed id and resumes from the remaining matches.
    let complete = rows.len() < BATCH;
    let mut produced = 0;
    let mut last = previous.clone();
    for row in rows {
        last = row.id.to_string();
        if let Some(event) = classify(row) {
            produced += emit(db, event).await?;
        }
    }
    if complete {
        last = ceiling.to_string();
    }
    if last != previous {
        advance(db, OUTBOX_CURSOR, &previous, &last).await?;
    }
    Ok(produced)
}

fn classify(row: OutboxRow) -> Option<Event> {
    let at = stamp(&row.created_at);
    match row.audit_event.as_str() {
        "deployment.update" => {
            let deployment = row.payload_id?;
            let status = row.status?;
            if !matches!(status.as_str(), "ready" | "failed") || !row.event.contains(".deployments.") {
                return None;
            }
            Some(Event::Deployment {
                project: row.project_id,
                deployment,
                resource_type: row.resource_type.unwrap_or_default(),
                resource_id: row.resource_id.unwrap_or_default(),
                status,
                at,
            })
        }
        "membership.create" => {
            // Only a pending invitation is a notification; a direct add or an
            // accepted invitation is not.
            if row.project_id != TENANT || row.confirm != Some(0) || !row.event.contains(".memberships.") {
                return None;
            }
            Some(Event::Invitation {
                membership: row.payload_id?,
                user: row.user_id?,
                team_name: row.team_name.unwrap_or_default(),
                at,
            })
        }
        "transfer.create" | "transfer.update" => {
            let project = row.transfer_project?;
            let team = row.team_id.filter(|team| !team.is_empty())?;
            Some(Event::Transfer { project, team, at, claimed: row.audit_event == "transfer.update" })
        }
        "session.create" => {
            if row.project_id != TENANT {
                return None;
            }
            let session = row.payload_id.or_else(|| row.event.rsplit('.').nth(1).map(str::to_owned))?;
            Some(Event::Security { user: row.actor_id, session, at })
        }
        audit if audit.starts_with("backup.") => {
            let status = row.status?;
            if !matches!(status.as_str(), "completed" | "ready" | "success" | "failed") {
                return None;
            }
            Some(Event::Backup { project: row.project_id, backup: row.payload_id.unwrap_or_default(), status, at })
        }
        audit if audit.starts_with("usage.") => {
            if !row.event.contains("threshold") && !audit.contains("threshold") {
                return None;
            }
            Some(Event::Usage {
                project: row.project_id,
                metric: row.metric?,
                period: row.period.unwrap_or_default(),
                threshold: row.threshold,
                value: row.value,
                at,
            })
        }
        _ => None,
    }
}

async fn emit(db: &D1Database, event: Event) -> Result<usize> {
    match event {
        Event::Deployment { project, deployment, resource_type, resource_id, status, at } => {
            let Some(project) = load_project(db, &project).await? else { return Ok(0) };
            let succeeded = status == "ready";
            let (headline, state) =
                if succeeded { ("Deployment succeeded", "succeeded") } else { ("Deployment failed", "failed") };
            let resource =
                if resource_type.is_empty() { resource_id } else { format!("{resource_type} '{resource_id}'") };
            let body = format!("Deployment {deployment} for {resource} in project '{}' {state}.", project.name);
            let dedupe = format!("deployment:{}:{deployment}:{status}", project.id);
            let recipients = members(db, &project).await?;
            insert(
                db,
                &project,
                &recipients,
                &dedupe,
                if succeeded { "success" } else { "error" },
                headline,
                &body,
                &at,
            )
            .await
        }
        Event::Backup { project, backup, status, at } => {
            let Some(project) = load_project(db, &project).await? else { return Ok(0) };
            let succeeded = status != "failed";
            let id = if backup.is_empty() { "backup" } else { backup.as_str() };
            let body = format!(
                "Backup {id} for project '{}' {}.",
                project.name,
                if succeeded { "completed" } else { "failed" }
            );
            let dedupe = format!("backup:{}:{id}:{status}", project.id);
            let recipients = members(db, &project).await?;
            insert(
                db,
                &project,
                &recipients,
                &dedupe,
                if succeeded { "success" } else { "error" },
                if succeeded { "Backup completed" } else { "Backup failed" },
                &body,
                &at,
            )
            .await
        }
        Event::Usage { project, metric, period, threshold, value, at } => {
            let Some(project) = load_project(db, &project).await? else { return Ok(0) };
            let mut body = metric.clone();
            if let (Some(value), Some(threshold)) = (value, threshold) {
                body.push_str(&format!(" reached {value} of the {threshold} threshold"));
            } else if let Some(threshold) = threshold {
                body.push_str(&format!(" reached the {threshold} threshold"));
            } else {
                body.push_str(" reached its usage threshold");
            }
            if !period.is_empty() {
                body.push_str(&format!(" for {period}"));
            }
            body.push('.');
            let dedupe = format!("usage:{}:{metric}:{period}:{}:{at}", project.id, threshold.unwrap_or_default());
            let recipients = members(db, &project).await?;
            insert(db, &project, &recipients, &dedupe, "warning", "Usage threshold reached", &body, &at).await
        }
        Event::Invitation { membership, user, team_name, at } => {
            let Some(project) = load_project(db, TENANT).await? else { return Ok(0) };
            let Some(recipient) = member(db, &user).await? else { return Ok(0) };
            let team = if team_name.is_empty() { "a team" } else { team_name.as_str() };
            let body = format!("You were invited to join {team}.");
            let dedupe = format!("invitation:{}:{membership}:{at}", project.id);
            insert(db, &project, &[recipient], &dedupe, "info", "Team invitation", &body, &at).await
        }
        Event::Transfer { project, team, at, claimed } => {
            let Some(project) = load_project(db, &project).await? else { return Ok(0) };
            let body = if claimed {
                format!("Project '{}' was transferred to your organization.", project.name)
            } else {
                format!("Project '{}' can be transferred to your organization.", project.name)
            };
            let dedupe = format!("transfer:{}:{}:{team}:{at}", project.id, if claimed { "claimed" } else { "offered" });
            let recipients = team_members(db, &team).await?;
            insert(
                db,
                &project,
                &recipients,
                &dedupe,
                if claimed { "success" } else { "info" },
                if claimed { "Project transferred" } else { "Project transfer" },
                &body,
                &at,
            )
            .await
        }
        Event::Security { user, session, at } => {
            let Some(project) = load_project(db, TENANT).await? else { return Ok(0) };
            let Some(recipient) = member(db, &user).await? else { return Ok(0) };
            let dedupe = format!("security:session:{session}");
            insert(
                db,
                &project,
                &[recipient],
                &dedupe,
                "info",
                "New sign-in",
                "A new sign-in was recorded for your account.",
                &at,
            )
            .await
        }
    }
}

#[derive(Deserialize)]
struct AlertRow {
    project_id: String,
    id: String,
    monitor_id: String,
    name: String,
    status: String,
    metric: String,
    comparator: String,
    threshold: f64,
    value: f64,
    severity: String,
    resolved_at: Option<String>,
    created_at: String,
    updated_at: String,
    cursor_row: i64,
}

async fn drain_alerts(db: &D1Database) -> Result<usize> {
    let previous = cursor(db, ALERT_CURSOR).await?;
    let (at, row) = decode_alert_cursor(&previous);
    let alerts = db
        .prepare(
            "SELECT project_id,id,monitor_id,name,status,metric,comparator,threshold,value,severity,
                    resolved_at,created_at,updated_at,rowid AS cursor_row
             FROM platform_monitor_alerts
             WHERE updated_at>?1 OR (updated_at=?1 AND rowid>?2)
             ORDER BY updated_at,rowid LIMIT ?3",
        )
        .bind_refs([&D1Type::Text(&at), &D1Type::Integer(row as i32), &D1Type::Integer(BATCH as i32)])?
        .all()
        .await?
        .results::<AlertRow>()?;

    let mut produced = 0;
    let mut last = (at, row);
    for alert in alerts {
        last = (alert.updated_at.clone(), alert.cursor_row);
        produced += alert_notice(db, alert).await?;
    }
    if last != decode_alert_cursor(&previous) {
        advance(db, ALERT_CURSOR, &previous, &encode_alert_cursor(&last)?).await?;
    }
    Ok(produced)
}

async fn alert_notice(db: &D1Database, alert: AlertRow) -> Result<usize> {
    let Some(project) = load_project(db, &alert.project_id).await? else { return Ok(0) };
    let recipients = members(db, &project).await?;
    if recipients.is_empty() {
        return Ok(0);
    }
    let kind = if alert.severity.is_empty() { "warning" } else { alert.severity.as_str() };
    let comparator = match alert.comparator.as_str() {
        "greaterThan" => "above",
        "greaterThanEqual" => "at or above",
        "lessThan" => "below",
        "lessThanEqual" => "at or below",
        _ => "beyond",
    };
    let firing_headline = format!("[Firing] {} · {}", alert.name, project.name);
    let firing_body =
        format!("{} reached {}, {comparator} the {} threshold.", alert.metric, alert.value, alert.threshold);
    let firing = insert(
        db,
        &project,
        &recipients,
        &format!("monitor:{}:{}:{}:firing:{}", project.id, alert.monitor_id, alert.id, alert.created_at),
        kind,
        &firing_headline,
        &firing_body,
        &alert.created_at,
    )
    .await?;
    if alert.status == "firing" {
        return Ok(firing);
    }
    let resolved_headline = format!("[Resolved] {} · {}", alert.name, project.name);
    let resolved_body = format!(
        "{} is back to {}, no longer {comparator} the {} threshold.",
        alert.metric, alert.value, alert.threshold
    );
    let resolved_at = alert.resolved_at.as_deref().unwrap_or(&alert.updated_at);
    let resolved = insert(
        db,
        &project,
        &recipients,
        &format!("monitor:{}:{}:{}:resolved:{resolved_at}", project.id, alert.monitor_id, alert.id),
        kind,
        &resolved_headline,
        &resolved_body,
        resolved_at,
    )
    .await?;
    Ok(firing + resolved)
}

#[derive(Deserialize)]
struct Project {
    id: String,
    name: String,
    team_id: String,
    team_sequence: String,
    sequence: String,
}

async fn load_project(db: &D1Database, id: &str) -> Result<Option<Project>> {
    db.prepare(
        "SELECT p.id,
                coalesce(p.display_name,p.id) AS name,
                coalesce(json_extract(p.project_metadata,'$.teamId'),'') AS team_id,
                coalesce(CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT),'') AS team_sequence,
                CAST(coalesce(json_extract(p.project_metadata,'$.sourceSequence'),p.rowid) AS TEXT) AS sequence
         FROM platform_projects p WHERE p.id=?1",
    )
    .bind_refs([&D1Type::Text(id)])?
    .first(None)
    .await
}

#[derive(Deserialize)]
struct Recipient {
    id: String,
    sequence: String,
}

async fn members(db: &D1Database, project: &Project) -> Result<Vec<Recipient>> {
    db.prepare(
        "SELECT u.id,CAST(coalesce(u.source_sequence,u.rowid) AS TEXT) AS sequence
         FROM platform_projects p
         JOIN platform_teams t
           ON (t.project_id,t.id)=('console',json_extract(p.project_metadata,'$.teamId'))
         JOIN platform_memberships m ON (m.project_id,m.team_id)=(t.project_id,t.id)
         JOIN platform_users u ON (u.project_id,u.id)=(m.project_id,m.user_id)
         WHERE p.id=?1 AND m.confirmed=1 AND u.enabled=1 AND json_array_length(m.roles)>0
           AND (coalesce(json_extract(p.project_metadata,'$.teamInternalId'),'')=''
                OR CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=CAST(t.source_sequence AS TEXT))
         ORDER BY m.id LIMIT ?2",
    )
    .bind_refs([&D1Type::Text(&project.id), &D1Type::Integer(RECIPIENTS as i32)])?
    .all()
    .await?
    .results()
}

async fn team_members(db: &D1Database, team: &str) -> Result<Vec<Recipient>> {
    db.prepare(
        "SELECT u.id,CAST(coalesce(u.source_sequence,u.rowid) AS TEXT) AS sequence
         FROM platform_teams t
         JOIN platform_memberships m ON (m.project_id,m.team_id)=(t.project_id,t.id)
         JOIN platform_users u ON (u.project_id,u.id)=(m.project_id,m.user_id)
         WHERE t.project_id='console' AND t.id=?1 AND m.confirmed=1 AND u.enabled=1
           AND json_array_length(m.roles)>0
         ORDER BY m.id LIMIT ?2",
    )
    .bind_refs([&D1Type::Text(team), &D1Type::Integer(RECIPIENTS as i32)])?
    .all()
    .await?
    .results()
}

async fn member(db: &D1Database, user: &str) -> Result<Option<Recipient>> {
    db.prepare(
        "SELECT u.id,CAST(coalesce(u.source_sequence,u.rowid) AS TEXT) AS sequence
         FROM platform_users u
         WHERE u.project_id='console' AND u.id=?1 AND u.enabled=1",
    )
    .bind_refs([&D1Type::Text(user)])?
    .first(None)
    .await
}

#[allow(clippy::too_many_arguments)]
async fn insert(
    db: &D1Database,
    project: &Project,
    recipients: &[Recipient],
    dedupe: &str,
    kind: &str,
    title: &str,
    body: &str,
    at: &str,
) -> Result<usize> {
    let message_id = md5_hex(dedupe);
    let created = stamp(at);
    let title = clip(title);
    let body = clip(body);
    let mut statements = Vec::new();
    for recipient in recipients {
        if !valid_id(&recipient.id) {
            continue;
        }
        let recipient_hash = recipient_hash(recipient, project);
        let id = format!("{}_{recipient_hash}", &message_id[..19]);
        let permissions = serde_json::to_string(&[
            format!("read(\"user:{}\")", recipient.id),
            format!("update(\"user:{}\")", recipient.id),
            format!("delete(\"user:{}\")", recipient.id),
        ])?;
        statements.push(
            db.prepare(INSERT_NOTICE).bind_refs(
                [
                    D1Type::Text(&project.id),
                    D1Type::Text(&project.sequence),
                    D1Type::Text(&id),
                    D1Type::Text(&message_id),
                    D1Type::Text(&recipient_hash),
                    D1Type::Text(kind),
                    D1Type::Text(&recipient.id),
                    D1Type::Text(&recipient.sequence),
                    D1Type::Text(&project.team_id),
                    D1Type::Text(&project.team_sequence),
                    D1Type::Text(&title),
                    D1Type::Text(&body),
                    D1Type::Text(&permissions),
                    D1Type::Text(&created),
                ]
                .iter(),
            )?,
        );
    }
    if statements.is_empty() {
        return Ok(0);
    }
    let attempted = statements.len();
    db.batch(statements).await?;
    Ok(attempted)
}

fn recipient_hash(recipient: &Recipient, project: &Project) -> String {
    let key = format!(
        "console:{}:users:{}:{}:projects:{}:{}",
        recipient.id, recipient.id, recipient.sequence, project.id, project.sequence
    );
    md5_hex(&key)[..16].to_owned()
}

fn md5_hex(value: &str) -> String {
    format!("{:x}", Md5::digest(value.as_bytes()))
}

fn stamp(value: &str) -> String {
    if value.is_empty() { iso(Date::now().as_millis() as i64).unwrap_or_default() } else { value.to_owned() }
}

fn clip(value: &str) -> String {
    value.chars().take(TEXT_LIMIT).collect()
}

async fn cursor(db: &D1Database, name: &str) -> Result<String> {
    Ok(db
        .prepare("SELECT cursor FROM platform_worker_jobs WHERE name=?1")
        .bind_refs([&D1Type::Text(name)])?
        .first::<String>(Some("cursor"))
        .await?
        .unwrap_or_default())
}

/// Advance a cursor only when it still carries the value that was read. A
/// concurrent request that already moved it further wins; this one keeps its
/// idempotent writes and leaves the newer position alone.
async fn advance(db: &D1Database, name: &str, from: &str, to: &str) -> Result<()> {
    db.prepare(
        "INSERT INTO platform_worker_jobs(name,last_started_ms,last_finished_ms,runs,observed,cursor)
         VALUES(?1,0,0,0,0,?2)
         ON CONFLICT(name) DO UPDATE SET cursor=excluded.cursor
         WHERE platform_worker_jobs.cursor=?3",
    )
    .bind_refs([&D1Type::Text(name), &D1Type::Text(to), &D1Type::Text(from)])?
    .run()
    .await?;
    Ok(())
}

fn decode_alert_cursor(raw: &str) -> (String, i64) {
    serde_json::from_str::<(String, i64)>(raw).unwrap_or_default()
}

fn encode_alert_cursor(value: &(String, i64)) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}
