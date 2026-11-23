use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Result,
    d1::{D1Database, D1Type},
};

use crate::{databases::valid_id, permissions};

use super::protocol::ACTIONS;

pub const BATCH: usize = 4;

#[derive(Deserialize)]
pub struct Outbox {
    pub id: String,
    event: String,
    audit_event: String,
    audit_resource: String,
    payload: String,
    pub created_at: String,
    parent_acl: Option<String>,
    child_security: Option<u8>,
    resource_version: Option<String>,
    hidden_fields: Option<String>,
}

pub async fn pending(db: &D1Database, project: &str, after: &str) -> Result<Vec<Outbox>> {
    db.prepare(
        "SELECT CAST(e.id AS TEXT) AS id, e.event, e.audit_event, e.audit_resource, e.payload, e.created_at,
                a.parent_acl, a.child_security, a.resource_version, a.hidden_fields
         FROM platform_outbox e LEFT JOIN platform_realtime_acl a ON a.outbox_id = e.id
         WHERE e.project_id = ?1 AND e.id > CAST(?2 AS INTEGER) ORDER BY e.id LIMIT ?3",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(after), &D1Type::Integer(BATCH as i32)])?
    .all()
    .await?
    .results()
}

struct ReadAcl {
    grants: [Vec<String>; 2],
}

impl ReadAcl {
    fn permits(&self, roles: &[String]) -> bool {
        self.grants.iter().all(|grants| grants.iter().any(|role| roles.contains(role)))
    }
}

enum Audience {
    User(String),
    Team(String),
    Member { team: String, user: String, removed: bool },
    Data(ReadAcl),
}

pub struct Event {
    pub channels: Vec<String>,
    pub events: Vec<String>,
    payload: Value,
    audience: Audience,
}

impl Event {
    pub fn payload(&self, user: &str, roles: &[String], policy: &Value) -> Option<Value> {
        let allowed = match &self.audience {
            Audience::User(id) => !user.is_empty() && user == id,
            Audience::Team(team) => roles.contains(team),
            Audience::Member { team, user: target, removed } => roles.contains(team) || (*removed && user == target),
            Audience::Data(acl) => acl.permits(roles),
        };
        if !allowed {
            return None;
        }
        let mut payload = self.payload.clone();
        if let Audience::Member { user: target, .. } = &self.audience
            && user != target
        {
            for (field, setting, default, value) in [
                ("userId", "membershipsUserId", true, json!("")),
                ("userName", "membershipsUserName", true, json!("")),
                ("userEmail", "membershipsUserEmail", true, json!("")),
                ("userPhone", "membershipsUserPhone", true, json!("")),
                ("mfa", "membershipsMfa", true, json!(false)),
                ("userAccessedAt", "membershipsUserAccessedAt", false, json!("")),
            ] {
                if !policy[setting].as_bool().unwrap_or(default) {
                    payload[field] = value;
                }
            }
        }
        Some(payload)
    }
}

#[derive(Deserialize)]
struct CurrentAcl {
    parent: String,
    child: Option<String>,
    kind: String,
    resource_version: Option<String>,
    hidden: String,
}

impl Outbox {
    pub async fn project(&self, db: &D1Database, project: &str, services: &Value) -> Result<Option<Event>> {
        let mut payload: Value = serde_json::from_str(&self.payload)?;
        let Some(fields) = payload.as_object_mut() else {
            return Ok(None);
        };
        if self.event.starts_with("users.") || self.event.starts_with("teams.") {
            for key in [
                "password",
                "passwordHash",
                "hash",
                "hashOptions",
                "passwordHistory",
                "secret",
                "providerAccessToken",
                "providerRefreshToken",
                "providerIdToken",
                "mfaRecoveryCodes",
                "totpSecret",
                "authenticators",
                "identities",
                "sessions",
                "tokens",
                "challenges",
            ] {
                fields.remove(key);
            }
            return Ok(self.identity_event(payload, services));
        }
        let Some((family, action)) = self.audit_event.split_once('.') else {
            return Ok(None);
        };
        if !ACTIONS.contains(&action) {
            return Ok(None);
        }
        if family == "presence" {
            return self.presence(db, project, payload, services, action).await;
        }
        let parts = if family == "file" {
            resource_parts(&payload, "bucketId", None)
        } else if matches!(family, "row" | "document") {
            resource_parts(&payload, "$databaseId", Some(if family == "row" { "$tableId" } else { "$collectionId" }))
        } else {
            return Ok(None);
        };
        let Some((parent, collection, resource)) = parts else {
            return Ok(None);
        };
        let service = match family {
            "file" => "storage",
            "row" => "tablesdb",
            _ => "databases",
        };
        if services[service] == false {
            return Ok(None);
        }
        let Some(version) = self.resource_version.as_deref() else {
            return Ok(None);
        };
        let acl = if let Some(collection) = collection {
            current_record(db, [project, parent, collection, resource]).await?
        } else {
            current_file(db, [project, parent, resource]).await?
        };
        let Some(acl) = acl else {
            return Ok(None);
        };
        if acl
            .resource_version
            .as_deref()
            .map_or(action != "delete", |current| current != version || action == "delete")
        {
            return Ok(None);
        }
        let mut snapshot = read_roles(&serde_json::from_str(self.parent_acl.as_deref().unwrap_or("[]"))?);
        if self.child_security == Some(1) {
            snapshot.extend(read_roles(&payload["$permissions"]));
        }
        let mut live = read_roles(&serde_json::from_str(&acl.parent)?);
        if let Some(child) = acl.child.as_deref() {
            // A null child with security enabled is represented by the historical grants on deletes.
            let child: Value = serde_json::from_str(child)?;
            live.extend(read_roles(if child.is_null() { &payload["$permissions"] } else { &child }));
        }
        if snapshot.is_empty() || live.is_empty() {
            return Ok(None);
        }
        let (channels, events) = match collection {
            Some(collection) => record_names(parent, collection, resource, action, &acl.kind, family == "row"),
            None => file_names(parent, resource, action),
        };
        let fields = payload.as_object_mut().expect("validated outbox object");
        fields.remove("$sequence");
        for hidden in [self.hidden_fields.as_deref().unwrap_or("[]"), acl.hidden.as_str()] {
            for field in serde_json::from_str::<Vec<String>>(hidden)? {
                fields.remove(&field);
            }
        }
        Ok(Some(Event { channels, events, payload, audience: Audience::Data(ReadAcl { grants: [snapshot, live] }) }))
    }

    async fn presence(
        &self,
        db: &D1Database,
        project: &str,
        payload: Value,
        services: &Value,
        action: &str,
    ) -> Result<Option<Event>> {
        if services["presences"] == false {
            return Ok(None);
        }
        let Some(id) = payload["$id"].as_str().filter(|id| valid_id(id)) else {
            return Ok(None);
        };
        let Some(version) = self.resource_version.as_deref() else {
            return Ok(None);
        };
        let snapshot = read_roles(&payload["$permissions"]);
        if snapshot.is_empty() {
            return Ok(None);
        }
        #[derive(Deserialize)]
        struct PresenceAcl {
            generation: String,
            grants: String,
        }
        let current = db
            .prepare(
                r#"SELECT generation, coalesce(json_extract(response,'$."$permissions"'),'[]') AS grants
                                     FROM platform_presences WHERE project_id = ?1 AND id = ?2"#,
            )
            .bind_refs([project, id].map(D1Type::Text).iter())?
            .first::<PresenceAcl>(None)
            .await?;
        let live = match (action, current) {
            ("delete", None) => snapshot.clone(),
            ("delete", Some(_)) => return Ok(None),
            (_, Some(current)) if current.generation == version => read_roles(&serde_json::from_str(&current.grants)?),
            _ => return Ok(None),
        };
        let mut channels = vec!["presences".to_owned(), format!("presences.{id}")];
        with_action(&mut channels, action);
        let events = names(&[vec![("presences", id)]], action, None);
        Ok(Some(Event { channels, events, payload, audience: Audience::Data(ReadAcl { grants: [snapshot, live] }) }))
    }

    fn identity_event(&self, payload: Value, services: &Value) -> Option<Event> {
        let user = self
            .audit_resource
            .strip_prefix("user/")
            .or_else(|| if self.audit_event == "identity.delete" { payload["userId"].as_str() } else { None });
        if let Some(user) = user.filter(|user| valid_id(user)) {
            let suffix = self.event.strip_prefix(&format!("users.{user}."))?;
            let mut channels = vec!["account".to_owned(), format!("account.{user}")];
            let mut nested = None;
            let mut action = suffix.split('.').next()?;
            let mut attr = suffix.split_once('.').map(|(_, attr)| attr);
            if !ACTIONS.contains(&action) {
                let id = payload.get("$id")?.as_str().filter(|id| valid_id(id))?;
                let sub = action;
                let tail = suffix.strip_prefix(&format!("{sub}.{id}."))?;
                nested = Some((sub, id));
                action = tail.split('.').next()?;
                attr = tail.split_once('.').map(|(_, attr)| attr);
            } else {
                with_action(&mut channels, action);
            }
            if !ACTIONS.contains(&action) {
                return None;
            }
            let mut levels = vec![("users", user)];
            levels.extend(nested);
            let events = names(&[levels], action, attr);
            let audience = Audience::User(user.to_owned());
            return Some(Event { channels, events, payload, audience });
        }
        if services["teams"] == false {
            return None;
        }
        let team = self.audit_resource.strip_prefix("team/").filter(|id| valid_id(id))?;
        let suffix = self.event.strip_prefix(&format!("teams.{team}."))?;
        let mut levels = vec![("teams", team)];
        let (mut channels, audience, operation) = if let Some(rest) = suffix.strip_prefix("memberships.") {
            let id = payload.get("$id")?.as_str().filter(|id| valid_id(id))?;
            let op = rest.strip_prefix(&format!("{id}."))?;
            let user = payload["userId"].as_str().unwrap_or_default().to_owned();
            levels.push(("memberships", id));
            (
                vec!["memberships".to_owned(), format!("memberships.{id}")],
                Audience::Member { team: format!("team:{team}"), user, removed: op == "delete" },
                op,
            )
        } else {
            (vec!["teams".to_owned(), format!("teams.{team}")], Audience::Team(format!("team:{team}")), suffix)
        };
        let (action, attr) = operation.split_once('.').map_or((operation, None), |(action, attr)| (action, Some(attr)));
        if !ACTIONS.contains(&action) {
            return None;
        }
        with_action(&mut channels, action);
        let events = names(&[levels], action, attr);
        Some(Event { channels, events, payload, audience })
    }
}

fn read_roles(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|grant| permissions::parse(grant, false))
        .filter_map(|(action, role)| (action == "read").then(|| role.to_owned()))
        .collect()
}

fn resource_parts<'a>(
    payload: &'a Value,
    parent: &str,
    nested: Option<&str>,
) -> Option<(&'a str, Option<&'a str>, &'a str)> {
    let parent = payload[parent].as_str().filter(|id| valid_id(id))?;
    let nested = match nested {
        Some(field) => Some(payload[field].as_str().filter(|id| valid_id(id))?),
        None => None,
    };
    let id = payload["$id"].as_str().filter(|id| valid_id(id))?;
    Some((parent, nested, id))
}

async fn current_record(db: &D1Database, ids: [&str; 4]) -> Result<Option<CurrentAcl>> {
    db.prepare(r#"SELECT coalesce(json_extract(c.response,'$."$permissions"'),'[]') AS parent,
       CASE WHEN json_extract(c.response,'$.documentSecurity') = 1
            THEN CASE WHEN r.id IS NULL THEN 'null' ELSE coalesce(json_extract(r.response,'$."$permissions"'),'[]') END END AS child,
       d.type AS kind, CAST(coalesce(r.source_sequence,r.rowid) AS TEXT) AS resource_version,
       (SELECT json_group_array(s.key) FROM platform_collection_schema s
        WHERE (s.project_id,s.database_id,s.collection_id) = (c.project_id,c.database_id,c.id)
          AND s.kind = 'attribute' AND (
              coalesce(json_extract(s.definition,'$.status'),'available') <> 'available'
              OR json_extract(s.definition,'$.type') = 'relationship'
              OR json_extract(s.definition,'$.encrypt') = 1 OR json_extract(s.definition,'$.encrypted') = 1)) AS hidden
       FROM platform_collection_catalog c
       JOIN platform_database_catalog d ON (d.project_id,d.id) = (c.project_id,c.database_id)
       LEFT JOIN platform_data_records r ON (r.project_id,r.database_id,r.collection_id) = (c.project_id,c.database_id,c.id) AND r.id = ?4
       WHERE (c.project_id,c.database_id,c.id) = (?1,?2,?3) AND d.type IN ('legacy','tablesdb')
         AND json_extract(c.response,'$.enabled') = 1 AND json_extract(d.response,'$.enabled') = 1"#)
        .bind_refs(ids.map(D1Type::Text).iter())?.first(None).await
}

async fn current_file(db: &D1Database, ids: [&str; 3]) -> Result<Option<CurrentAcl>> {
    db.prepare(r#"SELECT coalesce(json_extract(b.response,'$."$permissions"'),'[]') AS parent,
       CASE WHEN json_extract(b.response,'$.fileSecurity') = 1
            THEN CASE WHEN f.id IS NULL THEN 'null' ELSE coalesce(json_extract(f.response,'$."$permissions"'),'[]') END END AS child,
       'storage' AS kind, f.object_key AS resource_version, '[]' AS hidden
       FROM platform_storage_buckets b LEFT JOIN platform_storage_files f
         ON (b.project_id,b.id,b.generation) = (f.project_id,f.bucket_id,f.bucket_generation) AND f.id = ?3
       WHERE (b.project_id,b.id) = (?1,?2) AND json_extract(b.response,'$.enabled') = 1
         AND (f.id IS NULL OR f.state = 'ready')"#)
        .bind_refs(ids.map(D1Type::Text).iter())?.first(None).await
}

fn record_names(
    database: &str,
    collection: &str,
    record: &str,
    action: &str,
    kind: &str,
    row: bool,
) -> (Vec<String>, Vec<String>) {
    let mut channels = vec!["documents".to_owned()];
    for (namespace, parents, items) in
        [("databases", "collections", "documents"), ("databases", "tables", "rows"), ("tablesdb", "tables", "rows")]
    {
        let base = format!("{namespace}.{database}.{parents}.{collection}.{items}");
        if items == "rows" && !channels.iter().any(|channel| channel == "rows") {
            channels.push("rows".to_owned());
        }
        channels.push(base.clone());
        channels.push(format!("{base}.{record}"));
    }
    with_action(&mut channels, action);
    let legacy = vec![("databases", database), ("collections", collection), ("documents", record)];
    let tables = vec![("databases", database), ("tables", collection), ("rows", record)];
    let native = vec![("tablesdb", database), ("tables", collection), ("rows", record)];
    let levels = if kind == "tablesdb" {
        vec![native, legacy, tables]
    } else if row {
        vec![tables, legacy]
    } else {
        vec![legacy, tables]
    };
    (channels, names(&levels, action, None))
}

fn file_names(bucket: &str, file: &str, action: &str) -> (Vec<String>, Vec<String>) {
    let mut channels =
        vec!["files".to_owned(), format!("buckets.{bucket}.files"), format!("buckets.{bucket}.files.{file}")];
    with_action(&mut channels, action);
    (channels, names(&[vec![("buckets", bucket), ("files", file)]], action, None))
}

fn with_action(channels: &mut Vec<String>, action: &str) {
    let suffixed: Vec<_> = channels
        .iter()
        .filter(|channel| {
            channel.starts_with("account.")
                || channel.rsplit('.').take(2).any(|part| {
                    matches!(part, "account" | "documents" | "rows" | "files" | "teams" | "memberships" | "presences")
                })
        })
        .map(|channel| format!("{channel}.{action}"))
        .collect();
    channels.extend(suffixed);
}

fn names(alternates: &[Vec<(&str, &str)>], action: &str, attribute: Option<&str>) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let count = alternates.first().map_or(0, Vec::len);
    for depth in (1..=count).rev() {
        let mut suffixes = Vec::new();
        if depth == count {
            if let Some(attribute) = attribute {
                suffixes.push(format!(".{action}.{attribute}"));
            }
            suffixes.push(format!(".{action}"));
        }
        suffixes.push(String::new());
        for suffix in suffixes {
            let masks: &[usize] = match depth {
                1 => &[0, 1],
                2 => &[0, 3, 2, 1],
                3 if alternates[0][0].0 == "tablesdb" => &[0, 7, 1, 2, 3, 4, 5, 6],
                3 => &[0, 7, 2, 3, 1, 4, 5, 6],
                _ => unreachable!("realtime paths contain at most three resources"),
            };
            for mask in masks {
                for alternate in alternates {
                    let base = alternate
                        .iter()
                        .take(depth)
                        .enumerate()
                        .flat_map(|(index, (kind, id))| [*kind, if mask & (1 << index) == 0 { *id } else { "*" }])
                        .collect::<Vec<_>>()
                        .join(".");
                    let name = base + &suffix;
                    if seen.insert(name.clone()) {
                        result.push(name);
                    }
                }
            }
        }
    }
    result
}
