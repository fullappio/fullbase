use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use worker::{Date, Response, Result, js_sys::Date as JsDate};

use super::{Change, Schema, Target, schema};
use crate::{access::Denial, permissions::format as permission};

impl Target<'_> {
    pub(super) async fn upsert(
        &self,
        id: &str,
        data: &Map<String, Value>,
        permissions: Option<Vec<String>>,
        request_time: Option<DateTime<Utc>>,
        schema: &Schema,
    ) -> Result<Response> {
        if data.iter().any(|(key, value)| user_attribute(key) && schema::is_operator(value)) {
            return schema::Problem::Unsupported("Attribute mutation operators have not been ported.")
                .response(self.item());
        }
        let read_grants = self.roles.iter().map(|role| permission("read", role)).collect::<Vec<_>>();
        let read_grants = serde_json::to_string(&read_grants)?;
        let create_grants = self.roles.iter().map(|role| permission("create", role)).collect::<Vec<_>>();
        let create_grants = serde_json::to_string(&create_grants)?;

        for _ in 0..4 {
            let mut next = data.clone();
            let snapshot = self.snapshot(id, &read_grants).await?;
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let Some(snapshot) = snapshot else {
                let grants = permissions.clone().unwrap_or_else(|| self.default_grants());
                if let Err(problem) = self.prepare_create(&mut next, id, grants, &now, schema) {
                    return problem.response(self.item());
                }
                let change = Change { previous: None, allowed_actions: &create_grants, check_unique: true };
                if let Some(response) = self.store(id, "upsert", next, change, &now, schema).await? {
                    return Ok(response);
                }
                continue;
            };
            if snapshot.granted == 0 && snapshot.read_granted == 0 {
                return Denial::Unauthorized.response();
            }
            let current: Map<String, Value> = serde_json::from_str(&snapshot.response)?;
            if let Err(problem) =
                schema::validate(self.family, &schema.attributes, &mut next, Some(&current), self.privileged)
            {
                return problem.response(self.item());
            }
            let same_permissions = permissions.as_deref().is_none_or(|permissions| {
                current.get("$permissions").and_then(Value::as_array).is_some_and(|stored| {
                    stored.len() == permissions.len()
                        && stored
                            .iter()
                            .all(|grant| grant.as_str().is_some_and(|grant| permissions.iter().any(|p| p == grant)))
                })
            });
            let same_data = next
                .iter()
                .filter(|(key, _)| user_attribute(key))
                .all(|(key, value)| current.get(key).unwrap_or(&Value::Null) == value)
                && current.keys().filter(|key| user_attribute(key)).all(|key| next.contains_key(key));
            let unchanged = same_permissions && same_data;
            let (value, allowed_actions) = if unchanged {
                if snapshot.read_granted == 0 {
                    return Denial::Unauthorized.response();
                }
                (current, read_grants.as_str())
            } else {
                if snapshot.granted == 0 {
                    return Denial::Unauthorized.response();
                }
                let old_updated_at =
                    current.get("$updatedAt").and_then(Value::as_str).and_then(schema::parse_timestamp);
                if old_updated_at.zip(request_time).is_some_and(|(old, requested)| old > requested) {
                    return self.update_conflict();
                }
                if let Err(problem) = schema::complete_upsert(&schema.attributes, &mut next, &current) {
                    return problem.response(self.item());
                }
                for key in ["$id", "$databaseId", "$collectionId", "$sequence", "$createdAt"]
                    .into_iter()
                    .chain(schema.hidden.iter().map(String::as_str))
                {
                    if let Some(value) = current.get(key) {
                        next.entry(key.to_owned()).or_insert_with(|| value.clone());
                    }
                }
                if !same_permissions && let Some(permissions) = &permissions {
                    next.insert("$permissions".to_owned(), Value::from(permissions.clone()));
                } else if let Some(value) = current.get("$permissions") {
                    next.insert("$permissions".to_owned(), value.clone());
                }
                next.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now.as_str()));
                schema::normalize_relationships(&schema.attributes, &mut next);
                (next, self.args[3])
            };
            let change = Change { previous: Some(&snapshot), allowed_actions, check_unique: !unchanged };
            if let Some(response) = self.store(id, "upsert", value, change, &now, schema).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }
}

fn user_attribute(key: &str) -> bool {
    !matches!(
        key,
        "$id"
            | "$databaseId"
            | "$collectionId"
            | "$tableId"
            | "$sequence"
            | "$permissions"
            | "$createdAt"
            | "$updatedAt"
            | "$tenant"
            | "$collection"
    )
}
