use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Error, Response, Result, d1::D1Type, js_sys::Date as JsDate};

use super::{
    ColumnResponse, Target, UNIQUE_INDEXES, create_target, record_event_namespace, same_schema, same_unique_values,
};
use crate::{
    access::Denial, collections::collection_missing, databases::valid_id, http, identifiers, origin, permissions,
};

#[derive(Deserialize)]
struct Decision {
    rejection: Option<String>,
}

impl Target<'_> {
    pub(super) async fn bulk_create(&self, env: &Env, body: &Map<String, Value>, items: &[Value]) -> Result<Response> {
        let group = if self.tables() { "rows" } else { "documents" };
        let id_parameter = if self.tables() { "rowId" } else { "documentId" };
        let item = self.item();
        let [project, database, collection, _, _] = self.args;
        let max_items = batch_size(env);
        if items.len() > max_items {
            return http::error(
                400,
                "general_argument_invalid",
                &format!("Invalid `{group}` param: Value must be a valid array with no more than {max_items} items"),
            );
        }
        if body.get(id_parameter).is_some_and(|value| !value.is_null() && value.as_str() != Some("")) {
            return http::error(
                400,
                "general_bad_request",
                &format!(
                    "Param \"{id_parameter}\" is not allowed when creating multiple {group}, set \"$id\" on each instead."
                ),
            );
        }
        if body
            .get("permissions")
            .is_some_and(|value| !value.is_null() && value.as_array().is_none_or(|a| !a.is_empty()))
        {
            return http::error(
                400,
                "general_bad_request",
                &format!(
                    "Param \"permissions\" is disallowed when creating multiple {group}, set \"$permissions\" on each instead"
                ),
            );
        }
        if !self.privileged {
            return http::error(
                401,
                "general_unauthorized_scope",
                "The current user is not authorized to perform the requested action.",
            );
        }
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection);
        };
        if schema.has_relationships {
            let (namespace, structure) =
                if self.tables() { ("tablesDB", "columns") } else { ("databases", "attributes") };
            return http::error(
                400,
                "general_bad_request",
                &format!("Bulk create is not supported for {namespace} with relationship {structure}"),
            );
        }

        let namespace = record_event_namespace(self.family);
        let (parents, parent) = if self.tables() { ("tables", "table") } else { ("collections", "collection") };
        let resource = format!("database/{database}/{parent}/{collection}");
        let prefix = format!("{namespace}.{database}.{parents}.{collection}.{group}.");
        let audit = format!("{item}.create");
        let actor = self.actor.unwrap_or("");
        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let token = identifiers::mutation_token()?;
        let stage =
            self.db.prepare("INSERT INTO platform_record_batch (token, position, id, response) VALUES (?1,?2,?3,?4)");
        let mut statements = Vec::with_capacity(items.len() + 5);

        for (position, value) in items.iter().enumerate() {
            let Some(mut document) = (match value {
                Value::Object(fields) => Some(fields.clone()),
                Value::Array(empty) if empty.is_empty() => Some(Map::new()),
                Value::String(encoded) => serde_json::from_str(encoded).ok(),
                _ => None,
            }) else {
                return http::error(
                    400,
                    "general_argument_invalid",
                    &format!("Invalid `{group}` param: Expected JSON objects"),
                );
            };
            let provided_id = document.remove("$id");
            let id = match provided_id.as_ref() {
                None | Some(Value::Null) => identifiers::unique()?,
                Some(value) if value.as_str() == Some("unique()") => identifiers::unique()?,
                Some(Value::String(id)) if valid_id(id) => id.clone(),
                _ => {
                    return http::error(
                        400,
                        "general_bad_request",
                        "Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char",
                    );
                }
            };
            let provided = document.remove("$permissions");
            let permissions = match batch_permissions(provided, true) {
                Ok(permissions) => permissions,
                Err(message) => return http::error(400, "general_bad_request", message),
            };
            if let Err(problem) = self.prepare_create(&mut document, &id, permissions, &now, &schema) {
                return problem.response(item);
            }
            let payload = serde_json::to_string(&document)?;
            if payload.len()
                + token.len()
                + project.len()
                + actor.len()
                + prefix.len()
                + resource.len()
                + id.len()
                + 256
                > 2_000_000
            {
                return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.");
            }
            statements.push(
                stage.bind_refs(
                    [D1Type::Text(&token), D1Type::Integer(position as i32), D1Type::Text(&id), D1Type::Text(&payload)]
                        .iter(),
                )?,
            );
        }

        let eligible = create_target(self.family);
        let same_schema = same_schema("?7");
        let existing_values = same_unique_values("candidate.response", "stored.response");
        let staged_values = same_unique_values("candidate.response", "prior.response");
        statements.push(self.db.prepare(format!(r#"
            WITH candidates AS MATERIALIZED (
                SELECT position, id, response FROM platform_record_batch WHERE token=?6
            ), eligible AS MATERIALIZED ({eligible})
            UPDATE platform_record_batch
            SET first_sequence=(SELECT sequence FROM eligible),
                rejection=CASE
                  WHEN NOT EXISTS(SELECT 1 FROM eligible) THEN 'unauthorized'
                  WHEN NOT EXISTS({same_schema}) THEN 'schema_changed'
                  ELSE coalesce(
                    (SELECT 'duplicate:' || candidate.id FROM candidates candidate
                     WHERE EXISTS(SELECT 1 FROM candidates prior WHERE prior.id=candidate.id AND prior.position<candidate.position)
                     ORDER BY candidate.position LIMIT 1),
                    (SELECT 'duplicate:' || candidate.id FROM candidates candidate
                     JOIN platform_data_records stored ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,candidate.id)
                     ORDER BY candidate.position LIMIT 1),
                    CASE WHEN EXISTS(
                      SELECT 1 FROM ({UNIQUE_INDEXES}) idx CROSS JOIN candidates candidate
                      WHERE EXISTS(SELECT 1 FROM platform_data_records stored
                          WHERE (stored.project_id,stored.database_id,stored.collection_id)=(?1,?2,?3) AND {existing_values})
                        OR EXISTS(SELECT 1 FROM candidates prior WHERE prior.position<candidate.position AND {staged_values})
                    ) THEN 'unique_conflict' END
                  ) END
            WHERE token=?6 AND position=0
            RETURNING rejection
        "#))
            .bind_refs(self.args.into_iter().chain([token.as_str(), &schema.revision]).map(D1Type::Text).collect::<Vec<_>>().iter())?);

        let scope = [project, database, collection, &token].map(D1Type::Text);
        statements.push(self.db.prepare(r#"
            INSERT INTO platform_data_records (project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
            SELECT ?1,?2,?3,item.id,decision.first_sequence+item.position,
                   json_set(item.response,'$."$sequence"',CAST(decision.first_sequence+item.position AS TEXT)),?4
            FROM platform_record_batch item
            JOIN platform_record_batch decision ON decision.token=item.token AND decision.position=0
            WHERE item.token=?4 AND decision.rejection IS NULL AND decision.first_sequence IS NOT NULL
            ORDER BY item.position
        "#).bind_refs(scope.iter())?);
        let written = r#"
            FROM platform_record_batch item
            JOIN platform_data_records stored
              ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,item.id)
            WHERE item.token=?4 AND stored.mutation_token=?4
            ORDER BY item.position
        "#;
        statements.push(
            self.db
                .prepare(format!(
                    r#"
            INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
            SELECT ?1,?5,?6 || item.id || '.create',?7,?8,
                   CASE WHEN ?9='row' THEN json_set(json_remove(stored.response,'$."$collectionId"'),'$."$tableId"',?3)
                        ELSE stored.response END,?10
            {written}
        "#
                ))
                .bind_refs(
                    scope.iter().chain([actor, &prefix, &audit, &resource, item, &now].map(D1Type::Text).iter()),
                )?,
        );
        statements.push(self.db.prepare(format!("SELECT stored.response {written}")).bind_refs(scope.iter())?);
        statements.push(
            self.db
                .prepare("DELETE FROM platform_record_batch WHERE token=?1")
                .bind_refs([D1Type::Text(&token)].iter())?,
        );

        let results = self.db.batch(statements).await?;
        let Some([decision, _, _, read, _]) = results.get(items.len()..) else {
            return Err(Error::RustError("unexpected record batch result count".to_owned()));
        };
        let decision = decision
            .results::<Decision>()?
            .pop()
            .ok_or_else(|| Error::RustError("missing record batch decision".to_owned()))?;
        if let Some(rejection) = decision.rejection {
            return match rejection.as_str() {
                "unauthorized" => Denial::Unauthorized.response(),
                "schema_changed" => self.update_conflict(),
                "unique_conflict" => self.unique_conflict(),
                duplicate if duplicate.starts_with("duplicate:") => {
                    self.duplicate_record(&duplicate["duplicate:".len()..])
                }
                _ => Err(Error::RustError("unknown record batch rejection".to_owned())),
            };
        }
        let documents: Vec<_> = read
            .results::<ColumnResponse>()?
            .into_iter()
            .map(|row| self.public_record(&row.response, &schema))
            .collect::<Result<_>>()?;
        if documents.len() != items.len() {
            return Err(Error::RustError("incomplete record batch result".to_owned()));
        }
        Ok(http::json_response(&json!({"total": documents.len(), group: documents}))?.with_status(201))
    }
}

pub(super) fn batch_size(env: &Env) -> usize {
    origin::variable(env, "_APP_LIMIT_DATABASE_BATCH")
        .map_or(100, |value| value.parse::<isize>().unwrap_or_default().max(1) as usize)
}

pub(super) fn batch_permissions(
    provided: Option<Value>,
    aggregate: bool,
) -> std::result::Result<Vec<String>, &'static str> {
    let grants = match provided {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(grants)) => grants,
        _ => return Err("Permissions must be an array of strings."),
    };
    let mut result = Vec::new();
    for grant in grants {
        let grant = grant.as_str().ok_or("Every permission must be of type string.")?;
        let (action, role) = permissions::parse(grant, true).ok_or("Expected a valid permission")?;
        if !aggregate {
            result.push(grant.to_owned());
            continue;
        }
        let actions: &[&str] = if action == "write" { &["update", "delete"] } else { &[action] };
        for action in actions {
            let permission = permissions::format(action, role);
            if !result.contains(&permission) {
                result.push(permission);
            }
        }
    }
    Ok(result)
}
