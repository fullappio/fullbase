use serde::Deserialize;
use serde_json::Value;
use worker::{
    Date, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{access::Denial, account::iso, http};

use super::{Grant, missing, model_with_data};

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
