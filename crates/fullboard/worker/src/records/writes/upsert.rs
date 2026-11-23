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
        schema: &Schema,
    ) -> Result<Response> {
        if data.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value)) {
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
                let change =
                    Change { previous: None, allowed_actions: &create_grants, check_unique: true, write_record: true };
                if let Some(response) = self.store(id, "upsert", next, change, &now, schema).await? {
                    return Ok(response);
                }
                continue;
            };
            if snapshot.granted == 0 && snapshot.read_granted == 0 {
                return Denial::Unauthorized.response();
            }
            let current: Map<String, Value> = serde_json::from_str(&snapshot.response)?;
            let (unchanged, same_permissions) =
                match self.upsert_changes(&mut next, &current, permissions.as_deref(), schema) {
                    Ok(changes) => changes,
                    Err(problem) => return problem.response(self.item()),
                };
            let (value, allowed_actions) = if unchanged {
                if snapshot.read_granted == 0 {
                    return Denial::Unauthorized.response();
                }
                (current, read_grants.as_str())
            } else {
                if snapshot.granted == 0 {
                    return Denial::Unauthorized.response();
                }
                let replaced_permissions = if same_permissions { None } else { permissions.as_deref() };
                if let Err(problem) = prepare_replacement(&mut next, &current, replaced_permissions, &now, schema) {
                    return problem.response(self.item());
                }
                (next, self.args[3])
            };
            let change =
                Change { previous: Some(&snapshot), allowed_actions, check_unique: !unchanged, write_record: true };
            if let Some(response) = self.store(id, "upsert", value, change, &now, schema).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    pub(super) fn upsert_changes(
        &self,
        next: &mut Map<String, Value>,
        current: &Map<String, Value>,
        permissions: Option<&[String]>,
        schema: &Schema,
    ) -> std::result::Result<(bool, bool), schema::Problem> {
        schema::validate(self.family, &schema.attributes, next, Some(current), self.privileged)?;
        let same_permissions = permissions.is_none_or(|permissions| {
            current.get("$permissions").and_then(Value::as_array).is_some_and(|stored| {
                let mut stored: Vec<_> = stored.iter().filter_map(Value::as_str).collect();
                let mut incoming: Vec<_> = permissions.iter().map(String::as_str).collect();
                stored.sort_unstable();
                incoming.sort_unstable();
                stored == incoming
            })
        });
        let same_data = next
            .iter()
            .filter(|(key, _)| user_attribute(key))
            .all(|(key, value)| current.get(key).unwrap_or(&Value::Null) == value)
            && current.keys().filter(|key| user_attribute(key)).all(|key| next.contains_key(key));
        Ok((same_permissions && same_data, same_permissions))
    }
}

pub(super) fn prepare_replacement(
    next: &mut Map<String, Value>,
    current: &Map<String, Value>,
    permissions: Option<&[String]>,
    now: &str,
    schema: &Schema,
) -> std::result::Result<(), schema::Problem> {
    schema::complete_upsert(&schema.attributes, next, current)?;
    for key in ["$id", "$databaseId", "$collectionId", "$sequence", "$createdAt"]
        .into_iter()
        .chain(schema.hidden.iter().map(String::as_str))
    {
        if let Some(value) = current.get(key) {
            next.entry(key.to_owned()).or_insert_with(|| value.clone());
        }
    }
    if let Some(permissions) = permissions {
        next.insert("$permissions".to_owned(), serde_json::json!(permissions));
    } else if let Some(value) = current.get("$permissions") {
        next.insert("$permissions".to_owned(), value.clone());
    }
    next.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now));
    schema::normalize_relationships(&schema.attributes, next);
    Ok(())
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
