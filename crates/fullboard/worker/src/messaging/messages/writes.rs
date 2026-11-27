use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Denial,
    account::{input_named_fields, invalid_parameter, iso},
    http,
};

use super::input::{Channel, Input};
use super::{Grant, files_gate, json_response, missing, model_with_data};
use crate::messaging::create_id;

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const EVENT_DATA: &str = "json_remove(data,'$.image.url')";

#[derive(Deserialize)]
struct Deletion {
    sequence: String,
    revision: String,
    overdue: i32,
    response: String,
}

pub(super) async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let gate = grant.gate();
    let model = model_with_data(EVENT_DATA);
    let select = format!(
        "SELECT CAST(sequence AS TEXT) AS sequence, CAST(revision AS TEXT) AS revision,
                status='scheduled' AND coalesce(scheduled_at_ms,0)<{NOW_MS} AS overdue, {model} AS response
         FROM platform_messaging_messages WHERE project_id=?1 AND id=?4 AND ({gate})"
    );
    let delete = format!(
        "DELETE FROM platform_messaging_messages
         WHERE project_id=?1 AND id=?4 AND sequence=CAST(?5 AS INTEGER) AND revision=CAST(?6 AS INTEGER) AND ({gate})
           AND (status<>'scheduled' OR scheduled_at_ms>={NOW_MS}) RETURNING id"
    );
    let fixed = grant.bindings();
    let id_arg = D1Type::Text(id);
    for _ in 0..4 {
        let Some(previous) =
            db.prepare(&select).bind_refs(fixed.iter().chain([&id_arg]))?.first::<Deletion>(None).await?
        else {
            return missing(db, grant).await;
        };
        if previous.overdue != 0 {
            return already_scheduled();
        }
        let delete = db.prepare(&delete).bind_refs(fixed.iter().chain([
            &id_arg,
            &D1Type::Text(&previous.sequence),
            &D1Type::Text(&previous.revision),
        ]))?;
        let stamp = iso(Date::now().as_millis() as i64)?;
        let audit = grant.audit(
            db,
            &format!("messages.{id}.delete"),
            "message.delete",
            &format!("message/{id}"),
            "json(?6)",
            &previous.response,
            &stamp,
        )?;
        let result = db.batch(vec![delete, audit]).await?;
        if !result[0].results::<Value>()?.is_empty() {
            return Ok(Response::empty()?.with_status(204));
        }
    }
    conflict(db, grant).await
}

fn already_scheduled() -> Result<Response> {
    http::error(
        400,
        "message_already_scheduled",
        "Message with the requested ID has already been scheduled for delivery.",
    )
}

async fn conflict(db: &D1Database, grant: &Grant) -> Result<Response> {
    if !grant.current(db).await? {
        return Denial::Unauthorized.response();
    }
    http::error(409, "general_conflict", "The message changed concurrently. Retry the request.")
}

#[derive(Deserialize)]
struct Previous {
    sequence: String,
    revision: String,
    scheduled_at: Option<String>,
    scheduled_at_ms: Option<i64>,
    status: String,
    data: String,
    recipients: String,
}

#[derive(Deserialize)]
struct AssetFailure {
    failure: i32,
    image: i32,
}

const ASSETS: &str = "SELECT CASE
        WHEN b.id IS NULL THEN 1
        WHEN f.id IS NULL THEN 2
        WHEN json_extract(reference.value,'$.image')=1
         AND coalesce(json_extract(f.response,'$.mimeType'),'') NOT IN ('image/png','image/jpeg') THEN 3
        ELSE 0 END AS failure, coalesce(json_extract(reference.value,'$.image'),0) AS image
    FROM json_each(?5,'$.assets') reference
    LEFT JOIN platform_storage_buckets b ON b.project_id=?1 AND b.id=json_extract(reference.value,'$.bucketId')
    LEFT JOIN platform_storage_files f ON (f.project_id,f.bucket_id,f.bucket_generation)=(b.project_id,b.id,b.generation)
        AND f.id=json_extract(reference.value,'$.fileId') AND f.state='ready'";

const VALID_TARGETS: &str = "(SELECT count(DISTINCT t.id) FROM platform_messaging_targets t
    JOIN json_each(?5,'$.checkTargets') ids ON ids.value=t.id
    WHERE t.project_id=?1 AND t.provider_type=json_extract(?5,'$.channel'))
    =json_array_length(?5,'$.checkTargets')";

pub(super) async fn save(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    channel: Channel,
    update: Option<&str>,
) -> Result<Response> {
    let body = match input_named_fields(request, &channel.fields(), 1_048_576).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let id = if let Some(id) = update {
        id.to_owned()
    } else {
        let Some(id) = create_id(&body, "messageId")? else {
            return invalid_parameter("messageId", "Value must be a valid UID");
        };
        id
    };
    let input = match Input::parse(&body, channel, update.is_none()) {
        Ok(input) => input,
        Err((field, message)) => return invalid_parameter(field, message),
    };
    Write { env, db, grant, request, channel, id: &id, insert: update.is_none() }.run(&input).await
}

struct Write<'a> {
    env: &'a Env,
    db: &'a D1Database,
    grant: &'a Grant,
    request: &'a Request,
    channel: Channel,
    id: &'a str,
    insert: bool,
}

impl Write<'_> {
    async fn run(&self, input: &Input) -> Result<Response> {
        for _ in 0..4 {
            let previous = if self.insert {
                None
            } else {
                let Some(previous) = self.previous(Some(self.channel)).await? else {
                    return missing(self.db, self.grant).await;
                };
                Some(previous)
            };
            let data = match self.prepare(input, previous.as_ref()).await? {
                Ok(data) => data,
                Err(response) => return Ok(response),
            };
            if let Some(response) = self.store(&data).await? {
                return json_response(&serde_json::from_str(&response)?, if self.insert { 201 } else { 200 });
            }
            if !self.grant.current(self.db).await? {
                return Denial::Unauthorized.response();
            }
            if self.insert && self.previous(None).await?.is_some() {
                return http::error(
                    409,
                    "message_already_exists",
                    "Message with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
                );
            }
        }
        conflict(self.db, self.grant).await
    }

    async fn previous(&self, channel: Option<Channel>) -> Result<Option<Previous>> {
        let gate = self.grant.gate();
        let sql = format!(
            "SELECT CAST(sequence AS TEXT) AS sequence,CAST(revision AS TEXT) AS revision,
                    status,scheduled_at,scheduled_at_ms,data,
                    json_object('topics',json(topics),'users',json(users),'targets',json(targets)) AS recipients
             FROM platform_messaging_messages
             WHERE project_id=?1 AND id=?4 AND (?5='' OR provider_type=?5) AND ({gate})"
        );
        self.db
            .prepare(sql)
            .bind_refs(
                self.grant
                    .bindings()
                    .iter()
                    .chain([&D1Type::Text(self.id), &D1Type::Text(channel.map_or("", Channel::name))]),
            )?
            .first(None)
            .await
    }

    async fn prepare(
        &self,
        input: &Input,
        previous: Option<&Previous>,
    ) -> Result<std::result::Result<Value, Response>> {
        let mut recipients: Map<String, Value> =
            previous.map(|previous| serde_json::from_str(&previous.recipients)).transpose()?.unwrap_or_default();
        recipients.extend(input.recipients.clone());
        let data: Value =
            previous.map(|previous| serde_json::from_str(&previous.data)).transpose()?.unwrap_or_default();
        let mut data = match data {
            Value::Object(data) => data,
            _ => Map::new(),
        };
        data.extend(input.data.clone());
        if data.get("channelId").is_some_and(|value| value == "") {
            data.remove("channelId");
        }
        let attachments = nonempty(&data, "attachments");
        let image = self.channel == Channel::Push && (input.image.is_some() || nonempty(&data, "image"));

        let now = Date::now().as_millis() as i64;
        let old_status = previous.map(|previous| previous.status.as_str());
        let status = match (input.draft, input.scheduled.is_some(), old_status) {
            (Some(true), _, _) => "draft",
            (_, true, _) => "scheduled",
            (Some(false), false, _) | (None, false, None) => "processing",
            (None, false, Some(old)) => old,
        };
        let schedule_text = input
            .scheduled
            .as_ref()
            .map(|(date, _)| date.as_str())
            .or_else(|| previous.and_then(|row| row.scheduled_at.as_deref()));
        let schedule = input
            .scheduled
            .as_ref()
            .map(|(_, instant)| *instant)
            .or_else(|| previous.and_then(|row| row.scheduled_at_ms));

        if attachments && !self.may_read_files().await? {
            return Ok(Err(http::error(
                401,
                "general_unauthorized_scope",
                "Attachments require the files.read scope.",
            )?));
        }
        if status != "draft"
            && !["topics", "users", "targets"].into_iter().any(|field| nonempty(&recipients, field))
            && !(self.channel == Channel::Email && nonempty(&data, "emails"))
        {
            return Ok(Err(http::error(
                400,
                "message_missing_target",
                "Message with the requested ID has no recipients (topics, users, targets, or emails).",
            )?));
        }
        if let Some(previous) = previous {
            if let Some(response) = terminal(&previous.status)? {
                return Ok(Err(response));
            }
            if previous.status != "draft" && previous.scheduled_at_ms.is_some_and(|instant| instant < now) {
                return Ok(Err(already_scheduled()?));
            }
        }
        if status == "scheduled" && schedule.is_none() {
            return Ok(Err(http::error(
                400,
                "message_missing_schedule",
                "Message can not have status scheduled without a schedule.",
            )?));
        }
        if image && !self.may_read_files().await? {
            return Ok(Err(http::error(
                401,
                "general_unauthorized_scope",
                "Push notification images require the files.read scope.",
            )?));
        }
        let mut assets = input.data.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default();
        if let Some((bucket, id)) = &input.image {
            assets.push(json!({"bucketId":bucket,"fileId":id,"image":true}));
            data.insert("image".into(), json!({"bucketId":bucket,"fileId":id}));
        }
        if image {
            let image = &data["image"];
            let (Some(bucket), Some(id)) = (image["bucketId"].as_str(), image["fileId"].as_str()) else {
                return Ok(Err(http::error(404, "storage_file_not_found", "The requested file could not be found.")?));
            };
            let url = crate::storage::push::signed_url(
                self.env,
                self.request,
                &self.grant.project,
                bucket,
                id,
                schedule.unwrap_or(now) / 1000,
            )?;
            data.insert("image".into(), json!({"bucketId":bucket,"fileId":id,"url":url}));
        }
        let mut check_targets = Vec::new();
        if self.insert {
            for ids in [recipients.get("targets"), data.get("cc"), data.get("bcc")].into_iter().flatten() {
                if let Some(ids) = ids.as_array() {
                    check_targets.extend_from_slice(ids);
                }
            }
        }
        let due = match status {
            "scheduled" => schedule,
            "processing" => Some(now),
            _ => None,
        };
        let data = if self.channel == Channel::Push && data.is_empty() { json!([]) } else { Value::Object(data) };
        if data.to_string().chars().count() > 65_535 {
            return Ok(Err(invalid_parameter("data", "Message data exceeds 65535 characters")?));
        }
        let row = json!({
            "channel":self.channel.name(), "status":status, "data":data, "recipients":recipients,
            "scheduled":schedule_text, "scheduledMs":schedule, "due":due,
            "files":attachments || image, "assets":assets, "checkTargets":check_targets, "stamp":iso(now)?,
            "sequence":previous.map(|row| &row.sequence), "revision":previous.map(|row| &row.revision),
        });

        let target_check = self.db.prepare(format!(
            "SELECT ({VALID_TARGETS}) AS valid WHERE ?2 IS NOT NULL AND ?3 IS NOT NULL AND ?4 IS NOT NULL"
        ));
        let raw = row.to_string();
        let id = D1Type::Text(self.id);
        let data = D1Type::Text(&raw);
        let args = self.grant.bindings();
        let target_ok = target_check.bind_refs(args.iter().chain([&id, &data]))?.first::<i32>(Some("valid")).await?;
        if target_ok != Some(1) {
            let channel = self.channel.name();
            // app/config/errors.php MESSAGE_TARGET_NOT_{EMAIL,SMS,PUSH}.
            let description = match channel {
                "email" => "Message with the target ID is not an email target.",
                "sms" => "Message with the target ID is not an SMS target.",
                _ => "Message with the target ID is not a push target.",
            };
            return Ok(Err(http::error(400, &format!("message_target_not_{channel}"), description)?));
        }
        if let Some(failure) = self.db
            .prepare(format!("SELECT failure,image FROM ({ASSETS}) WHERE failure<>0 AND ?2 IS NOT NULL AND ?3 IS NOT NULL AND ?4 IS NOT NULL LIMIT 1"))
            .bind_refs(args.iter().chain([&id,&data]))?.first::<AssetFailure>(None).await?
        {
            let response = match failure.failure {
                1 => http::error(404,"storage_bucket_not_found","Storage bucket with the requested ID could not be found."),
                2 if failure.image==1 && self.insert => http::error(404,"storage_bucket_not_found","Storage bucket with the requested ID could not be found."),
                2 => http::error(404,"storage_file_not_found","The requested file could not be found."),
                _ => http::error(400,"storage_file_type_unsupported","The given file extension is not supported."),
            }?;
            return Ok(Err(response));
        }
        Ok(Ok(row))
    }

    async fn may_read_files(&self) -> Result<bool> {
        let gate = files_gate();
        Ok(self
            .db
            .prepare(format!("SELECT 1 AS allowed WHERE ?3 IS NOT NULL AND ({gate})"))
            .bind_refs(self.grant.bindings().iter())?
            .first::<i32>(Some("allowed"))
            .await?
            .is_some())
    }

    async fn store(&self, body: &Value) -> Result<Option<String>> {
        let gate = self.grant.gate();
        let files = files_gate();
        let allowed = format!(
            "({gate}) AND (json_extract(?5,'$.files')=0 OR ({files}))
              AND ({VALID_TARGETS}) AND NOT EXISTS (SELECT 1 FROM ({ASSETS}) WHERE failure<>0)"
        );
        let sql = if self.insert {
            format!(
                "INSERT INTO platform_messaging_messages
                    (project_id,id,created_at,updated_at,provider_type,status,data,topics,users,targets,
                     scheduled_at,scheduled_at_ms,dispatch_due_at_ms)
                 SELECT ?1,?4,json_extract(?5,'$.stamp'),json_extract(?5,'$.stamp'),json_extract(?5,'$.channel'),
                    json_extract(?5,'$.status'),json_extract(?5,'$.data'),
                    coalesce(json_extract(?5,'$.recipients.topics'),'[]'),coalesce(json_extract(?5,'$.recipients.users'),'[]'),
                    coalesce(json_extract(?5,'$.recipients.targets'),'[]'),json_extract(?5,'$.scheduled'),
                    json_extract(?5,'$.scheduledMs'),json_extract(?5,'$.due')
                 WHERE {allowed} ON CONFLICT(project_id,id) DO NOTHING RETURNING id"
            )
        } else {
            format!(
                "UPDATE platform_messaging_messages
                 SET status=json_extract(?5,'$.status'),data=json_extract(?5,'$.data'),
                    topics=json_extract(?5,'$.recipients.topics'),users=json_extract(?5,'$.recipients.users'),
                    targets=json_extract(?5,'$.recipients.targets'),scheduled_at=json_extract(?5,'$.scheduled'),
                    scheduled_at_ms=json_extract(?5,'$.scheduledMs'),dispatch_due_at_ms=json_extract(?5,'$.due'),
                    updated_at=json_extract(?5,'$.stamp'),revision=revision+1
                 WHERE project_id=?1 AND id=?4 AND {allowed}
                   AND sequence=CAST(json_extract(?5,'$.sequence') AS INTEGER)
                   AND revision=CAST(json_extract(?5,'$.revision') AS INTEGER)
                   AND (status='draft' OR scheduled_at_ms IS NULL OR scheduled_at_ms>={NOW_MS})
                 RETURNING id"
            )
        };
        let data = body.to_string();
        let fixed = self.grant.bindings();
        let id = D1Type::Text(self.id);
        let change = self.db.prepare(sql).bind_refs(fixed.iter().chain([&id, &D1Type::Text(&data)]))?;
        let action = if self.insert { "create" } else { "update" };
        let model = model_with_data(EVENT_DATA);
        let payload = format!("SELECT {model} FROM platform_messaging_messages WHERE project_id=?1 AND id=?6");
        let audit = self.grant.audit(
            self.db,
            &format!("messages.{}.{action}", self.id),
            &format!("message.{action}"),
            &format!("message/{}", self.id),
            &payload,
            self.id,
            body["stamp"].as_str().expect("validated timestamp"),
        )?;
        let model = super::model();
        let read = self
            .db
            .prepare(format!(
                "SELECT {model} AS response FROM platform_messaging_messages
            WHERE project_id=?1 AND id=?4 AND ({gate})"
            ))
            .bind_refs(fixed.iter().chain([&id]))?;
        let result = self.db.batch(vec![change, audit, read]).await?;
        if result[0].results::<Value>()?.is_empty() {
            return Ok(None);
        }
        let stored = result[2]
            .results::<crate::messaging::Stored>()?
            .into_iter()
            .next()
            .ok_or_else(|| worker::Error::RustError("missing message after write".into()))?;
        Ok(Some(stored.response))
    }
}

fn nonempty(data: &Map<String, Value>, field: &str) -> bool {
    match data.get(field) {
        Some(Value::Array(values)) => !values.is_empty(),
        Some(Value::Object(values)) => !values.is_empty(),
        _ => false,
    }
}

fn terminal(status: &str) -> Result<Option<Response>> {
    let (kind, description) = match status {
        "processing" => ("message_already_processing", "Message with the requested ID is already being processed."),
        "sent" => ("message_already_sent", "Message with the requested ID has already been sent."),
        "failed" => ("message_already_failed", "Message with the requested ID has already failed."),
        _ => return Ok(None),
    };
    http::error(400, kind, description).map(Some)
}
