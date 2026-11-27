mod input;
mod writes;

use serde_json::Value;
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{Denial, Scope},
    account::invalid_parameter,
    catalog_page,
    collections::decode_id,
    database_queries::Catalog,
    http, project,
};

use super::{Grant, json_response, page};
use input::Channel;

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Get(&'a str),
    Targets(&'a str),
    Delete(&'a str),
    Create(Channel),
    Update(Channel, &'a str),
}

impl<'a> Route<'a> {
    pub(crate) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let path = path.strip_prefix("/v1/messaging/messages")?;
        if path.is_empty() {
            return (*method == Method::Get).then_some(Self::List);
        }
        let id = path.strip_prefix('/')?;
        match (method, id.split_once('/')) {
            (Method::Get, Some((id, "targets"))) if !id.is_empty() => Some(Self::Targets(id)),
            (Method::Get, None) if !id.is_empty() => Some(Self::Get(id)),
            (Method::Delete, None) if !id.is_empty() => Some(Self::Delete(id)),
            (Method::Post, None) => Channel::parse(id).map(Self::Create),
            (Method::Patch, Some((channel, id))) if !id.is_empty() && !id.contains('/') => {
                Channel::parse(channel).map(|channel| Self::Update(channel, id))
            }
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let scope = if matches!(self, Self::Delete(_) | Self::Create(_) | Self::Update(..)) {
            Scope::MessagesWrite
        } else {
            Scope::MessagesRead
        };
        let grant = match Grant::authenticate(request, env, &db, scope).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };

        match self {
            Self::Create(channel) => writes::save(request, env, &db, &grant, channel, None).await,
            Self::Update(channel, id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter("messageId", "Value must be a valid UID");
                };
                writes::save(request, env, &db, &grant, channel, Some(&id)).await
            }
            Self::List => {
                let gate = grant.gate();
                let response = model();
                let source = format!(
                    "SELECT id AS cursor_key, rowid AS message_rowid, sequence, description, {response} AS response,
                            1 AS eligible
                     FROM platform_messaging_messages WHERE project_id=?1 AND ({gate})"
                );
                let mut result =
                    catalog_page::read_bound(request, &db, Catalog::Messages, &source, &grant.bindings(), "Message")
                        .await?;
                if let catalog_page::Page::Rows { documents, .. } = &mut result {
                    documents.iter_mut().filter_map(|document| document.get_mut("data")).for_each(php_arrays);
                }
                page(result, "messages")
            }
            Self::Get(id) | Self::Targets(id) | Self::Delete(id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter("messageId", "Value must be a valid UID");
                };
                if matches!(self, Self::Targets(_)) {
                    return targets(request, &db, &grant, &id).await;
                }
                if matches!(self, Self::Delete(_)) {
                    return writes::delete(&db, &grant, &id).await;
                }
                let gate = grant.gate();
                let response = model();
                let Some(response) = db
                    .prepare(format!(
                        "SELECT {response} AS response FROM platform_messaging_messages
                         WHERE project_id=?1 AND id=?4 AND ({gate})"
                    ))
                    .bind_refs(grant.bindings().iter().chain([&D1Type::Text(&id)]))?
                    .first::<String>(Some("response"))
                    .await?
                else {
                    return missing(&db, &grant).await;
                };
                json_response(&rendered(&response)?, 200)
            }
        }
    }
}

/// A stored message model as the reference answers it: the free-form `data`
/// is decoded into PHP arrays and encoded again, so an empty object anywhere
/// in it answers as `[]` (captured in messaging-message-read.json and
/// messaging-message-write.json).
pub(super) fn rendered(response: &str) -> Result<Value> {
    let mut model: Value = serde_json::from_str(response)?;
    if let Some(data) = model.get_mut("data") {
        php_arrays(data);
    }
    Ok(model)
}

fn php_arrays(value: &mut Value) {
    match value {
        Value::Object(map) if map.is_empty() => *value = Value::Array(Vec::new()),
        Value::Object(map) => map.values_mut().for_each(php_arrays),
        Value::Array(items) => items.iter_mut().for_each(php_arrays),
        _ => {}
    }
}

fn model() -> String {
    // The image URL is itself a read capability. Check files.read in the same
    // statement that reads the message and only pass the redacted model onward.
    let files = files_gate();
    model_with_data(&format!(
        "CASE WHEN json_type(data,'$.image.url') IS NULL OR ({files}) THEN data
              ELSE json_remove(data,'$.image.url') END"
    ))
}

fn files_gate() -> String {
    project::GRANTED.replace("?3", "json_array('files.read')")
}

fn model_with_data(data: &str) -> String {
    format!(
        "json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
         'providerType',provider_type,'topics',json(topics),'users',json(users),'targets',json(targets),
         'scheduledAt',scheduled_at,'deliveredAt',delivered_at,'deliveryErrors',coalesce(json(delivery_errors),json('[]')),
         'deliveredTotal',delivered_total,'status',status,'data',json({data}))"
    )
}

async fn targets(request: &Request, db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let gate = grant.gate();
    let args = grant.bindings();
    let id = D1Type::Text(id);
    let exists = db
        .prepare(format!(
            "SELECT 1 AS present FROM platform_messaging_messages WHERE project_id=?1 AND id=?4 AND ({gate})"
        ))
        .bind_refs(args.iter().chain([&id]))?
        .first::<i32>(Some("present"))
        .await?;
    if exists.is_none() {
        return missing(db, grant).await;
    }
    let source = format!(
        "SELECT t.id AS cursor_key,t.sequence,t.user_id,t.provider_type,t.provider_id,t.identifier,t.response,
                EXISTS (
                    SELECT 1 FROM platform_messaging_messages m JOIN json_each(m.targets) wanted
                    WHERE m.project_id=t.project_id AND m.id=?4 AND wanted.value=t.id
                ) AS eligible
         FROM platform_messaging_targets t WHERE t.project_id=?1 AND ({gate})"
    );
    let [project, proof, scopes] = args;
    let args = [project, proof, scopes, id];
    page(catalog_page::read_bound(request, db, Catalog::Targets, &source, &args, "Target").await?, "targets")
}

async fn missing(db: &D1Database, grant: &Grant) -> Result<Response> {
    if !grant.current(db).await? {
        return Denial::Unauthorized.response();
    }
    http::error(404, "message_not_found", "Message with the requested ID could not be found.")
}
