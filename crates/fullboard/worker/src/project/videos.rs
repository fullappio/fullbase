use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, authorize_named, private_json};
use crate::{
    access::Scope,
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    http, identifiers,
    project::list_query::{Field, Plan, bind_values, field},
};

pub(super) const READ: &[&str] = &["project.videos.profiles.read"];
pub(super) const WRITE: &[&str] = &["project.videos.profiles.write"];

/// Codec ids known to `app/config/videos-codecs.php`, and the subset enabled on
/// this instance. A create accepts only an enabled codec (reference
/// `WhiteList(enabledCodecs())`); a list accepts every known id and rejects a
/// disabled one with `video_codec_disabled` (`WhiteList(codecIds())`, then
/// `assertCodecEnabled()`).
const CODECS: &[&str] = &["h264", "hevc", "vp9"];
const ENABLED: &[&str] = &["h264"];

/// `Text(128)` descriptions: one for a value that is not a string or is longer
/// than 128 characters, one for the empty name the reference accepts but the
/// `platform_video_profiles` CHECK rejects.
const NAME: &str = "Value must be a valid string and no longer than 128 chars";
const NAME_EMPTY: &str = "Value must be a non-empty string of at most 128 characters";

/// Bounds of the numeric profile fields, with the reference `Range`
/// description (`number_format()` groups thousands). Create and update share
/// them, as the reference does.
const RANGES: &[(&str, i32, i32, &str)] = &[
    ("videoBitRate", 32, 20_000, "Value must be a valid range between 32 and 20,000"),
    ("audioBitRate", 32, 512, "Value must be a valid range between 32 and 512"),
    ("width", 16, 4_320, "Value must be a valid range between 16 and 4,320"),
    ("height", 16, 4_320, "Value must be a valid range between 16 and 4,320"),
];

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Create,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &worker::Method, action: &'a str) -> Option<Self> {
        let tail = action.strip_prefix("videos/profiles")?;
        if tail.is_empty() {
            return match method {
                worker::Method::Get => Some(Self::List),
                worker::Method::Post => Some(Self::Create),
                _ => None,
            };
        }
        let id = tail.strip_prefix('/').filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            worker::Method::Get => Some(Self::Get(id)),
            worker::Method::Patch => Some(Self::Update(id)),
            worker::Method::Delete => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub(super) fn scope(self) -> Scope {
        match self {
            Self::List | Self::Get(_) => Scope::ProjectRead,
            _ => Scope::ProjectWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        target: &str,
    ) -> Result<Response> {
        let read = matches!(self, Self::List | Self::Get(_));
        let names: &'static [&'static str] = if read { READ } else { WRITE };
        let (proof, actor) = match authorize_named(request, env, db, target, names).await? {
            Ok(identity) => identity,
            Err(response) => return Ok(response),
        };
        let scope = self.scope();
        let grant = Grant {
            project: target,
            proof: &proof,
            actor: &actor,
            scope,
            has_jwt: false,
            names: Some(names),
            trusted: false,
        };
        match self {
            Self::List => list(request, db, &grant).await,
            Self::Create => create(request, db, &grant).await,
            Self::Get(id) => get(db, &grant, id).await,
            Self::Update(id) => update(request, db, &grant, id).await,
            Self::Delete(id) => delete(db, &grant, id).await,
        }
    }
}

const FIELDS: &[Field] = &[
    field("search", "name", false),
    field("$id", "id", false),
    field("$createdAt", "created_at", false),
    field("$updatedAt", "updated_at", false),
    field("$sequence", "rowid", true),
];

async fn list(request: &Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    let plan = match Plan::parse(request, FIELDS, 1_000) {
        Ok(plan) => plan,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let codec = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| name == "codec")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_else(|| "h264".to_owned());
    let codec = match listed_codec(&codec) {
        Ok(codec) => codec,
        Err(response) => return Ok(response),
    };
    let (filter, mut values) = plan.filter_sql();
    let count_args: Vec<D1Type> =
        [grant.project, codec].map(D1Type::Text).into_iter().chain(bind_values(&values)).collect();
    let count = db
        .prepare(format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM platform_video_profiles WHERE project_id=?1 AND codec=?2 {filter} LIMIT 5000
             )"
        ))
        .bind_refs(count_args.iter())?
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0);
    let total = if plan.include_total { count.min(5000) } else { 0 };
    let (field, integer) = plan.order.first().map_or(("height", true), |(field, _)| (*field, *field == "rowid"));
    let cursor_sql = match plan.cursor() {
        Some((id, after)) => {
            // The reference resolves the cursor document on its own, without the
            // filters of the page, so a cursor naming a profile of another codec
            // still anchors the read.
            let row = db
                .prepare(format!(
                    "SELECT rowid AS seq, {field} AS value FROM platform_video_profiles WHERE project_id=?1 AND id=?2"
                ))
                .bind_refs([grant.project, id].map(D1Type::Text).iter())?
                .first::<CursorRow>(None)
                .await?;
            let Some(row) = row else {
                return http::error(
                    400,
                    "general_cursor_not_found",
                    &format!("Profile '{id}' for the 'cursor' value not found."),
                );
            };
            if row.value.is_null() {
                let attribute = FIELDS.iter().find(|candidate| candidate.sql == field).map_or(field, |f| f.name);
                return http::error(
                    400,
                    "database_query_order_null",
                    &format!(
                        "The order attribute '{attribute}' had a null value. \
                         Cursor pagination requires all documents order attribute values are non-null."
                    ),
                );
            }
            let (sql, cursor_values) =
                plan.cursor_condition(field, integer, row.seq, &row.value, after, "rowid").expect("cursor condition");
            values.extend(cursor_values);
            format!(" AND {sql}")
        }
        None => String::new(),
    };
    let order = plan.order_sql(&[("height", true)], "rowid");
    let mut args: Vec<D1Type> = [grant.project, codec].map(D1Type::Text).into_iter().collect();
    args.extend(bind_values(&values));
    args.push(D1Type::Integer(plan.limit as i32));
    args.push(D1Type::Integer(plan.offset as i32));
    let rows = db
        .prepare(format!(
            "SELECT {MODEL} AS response FROM platform_video_profiles
             WHERE project_id=?1 AND codec=?2 {filter} {cursor_sql}
             ORDER BY {order} LIMIT ?{} OFFSET ?{}",
            args.len() - 1,
            args.len()
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<Stored>()?;
    let documents = rows.into_iter().map(|row| view(&row.response)).collect::<Result<Vec<_>>>()?;
    private_json(&json!({"total": total, "profiles": documents}))
}

#[derive(Deserialize)]
struct CursorRow {
    seq: i64,
    value: Value,
}

async fn get(db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("profileId", "Value must be a valid UID");
    };
    let row = db
        .prepare(format!("SELECT {MODEL} AS response FROM platform_video_profiles WHERE project_id=?1 AND id=?2"))
        .bind_refs([grant.project, id.as_ref()].map(D1Type::Text).iter())?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => private_json(&view(&row)?),
        None => not_found(),
    }
}

async fn create(request: &mut Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let input = match input_named_fields(
        request,
        &["name", "videoBitRate", "audioBitRate", "width", "height", "codec"],
        16_384,
    )
    .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let name = match profile_name(&input) {
        Ok(name) => name,
        Err(response) => return Ok(response),
    };
    let (video, audio, width, height) = match profile_ranges(&input) {
        Ok(values) => values,
        Err(response) => return Ok(response),
    };
    let codec = match input.get("codec") {
        None | Some(Value::Null) => "h264",
        Some(Value::String(codec)) => match creatable_codec(codec) {
            Ok(codec) => codec,
            Err(response) => return Ok(response),
        },
        Some(_) => return Ok(codec_invalid(ENABLED)),
    };
    let id = identifiers::unique()?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_video_profiles
               (project_id,id,name,codec,video_bit_rate,audio_bit_rate,width,height,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
             ON CONFLICT DO NOTHING
             RETURNING {MODEL} AS response"
        ))
        .bind_refs(
            [
                D1Type::Text(grant.project),
                D1Type::Text(&id),
                D1Type::Text(&name),
                D1Type::Text(codec),
                D1Type::Integer(video),
                D1Type::Integer(audio),
                D1Type::Integer(width),
                D1Type::Integer(height),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let outbox = event(db, grant, &id, "create", &stamp)?;
    let results = match db.batch(vec![insert, outbox]).await {
        Ok(results) => results,
        Err(error) => {
            worker::console_error!("video profile create batch failed: {error}");
            return Err(error);
        }
    };
    match results[0].results::<Stored>()?.into_iter().next() {
        Some(row) => Ok(private_json(&view(&row.response)?)?.with_status(201)),
        None => conflict(),
    }
}

async fn update(request: &mut Request, db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("profileId", "Value must be a valid UID");
    };
    let input = match input_named_fields(request, &["name", "videoBitRate", "audioBitRate", "width", "height"], 16_384)
        .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let name = match profile_name(&input) {
        Ok(name) => name,
        Err(response) => return Ok(response),
    };
    let (video, audio, width, height) = match profile_ranges(&input) {
        Ok(values) => values,
        Err(response) => return Ok(response),
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let update = db
        .prepare(format!(
            "UPDATE platform_video_profiles SET name=?3,video_bit_rate=?4,audio_bit_rate=?5,
               width=?6,height=?7,updated_at=?8
             WHERE project_id=?1 AND id=?2
             RETURNING {MODEL} AS response"
        ))
        .bind_refs(
            [
                D1Type::Text(grant.project),
                D1Type::Text(id.as_ref()),
                D1Type::Text(&name),
                D1Type::Integer(video),
                D1Type::Integer(audio),
                D1Type::Integer(width),
                D1Type::Integer(height),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let outbox = event(db, grant, &id, "update", &stamp)?;
    let results = match db.batch(vec![update, outbox]).await {
        Ok(results) => results,
        Err(error) if error.to_string().contains("UNIQUE") => return conflict(),
        Err(error) => return Err(error),
    };
    match results[0].results::<Stored>()?.into_iter().next() {
        Some(row) => private_json(&view(&row.response)?),
        None => {
            let exists = db
                .prepare("SELECT 1 AS present FROM platform_video_profiles WHERE project_id=?1 AND id=?2")
                .bind_refs([grant.project, id.as_ref()].map(D1Type::Text).iter())?
                .first::<u8>(Some("present"))
                .await?
                .is_some();
            if exists { conflict() } else { not_found() }
        }
    }
}

async fn delete(db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("profileId", "Value must be a valid UID");
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    // The delete event carries the profile document, as the reference does, so
    // it is queued from the row before the row is removed.
    let outbox = event(db, grant, &id, "delete", &stamp)?;
    let delete = db
        .prepare("DELETE FROM platform_video_profiles WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([grant.project, id.as_ref()].map(D1Type::Text).iter())?;
    let results = db.batch(vec![outbox, delete]).await?;
    let Some(deleted) = results.get(1) else {
        return http::error(500, "general_server_error", "Failed to remove video profile from DB");
    };
    if deleted.results::<Value>()?.is_empty() {
        return not_found();
    }
    Ok(Response::empty()?.with_status(204))
}

fn event(
    db: &D1Database,
    grant: &Grant<'_>,
    id: &str,
    action: &str,
    stamp: &str,
) -> Result<worker::d1::D1PreparedStatement> {
    let name = format!("projects.{}.profiles.{id}.{action}", grant.project);
    let audit = format!("project.video-profile.{action}");
    let resource = format!("project.video-profile/{id}");
    db.prepare(format!(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,{MODEL},?6 FROM platform_video_profiles WHERE project_id=?1 AND id=?7",
    ))
    .bind_refs([grant.project, grant.actor, &name, &audit, &resource, stamp, id].map(D1Type::Text).iter())
}

fn error_result(result: Result<Response>) -> Response {
    result.unwrap_or_else(|_| Response::error("An internal server error occurred.", 500).unwrap())
}

fn missing(field: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{field}\" is not optional."))
}

/// A codec from the instance catalogue; a disabled one answers
/// `video_codec_disabled`, an unknown one `general_argument_invalid`.
fn listed_codec(codec: &str) -> std::result::Result<&'static str, Response> {
    let Some(codec) = CODECS.iter().copied().find(|candidate| *candidate == codec) else {
        return Err(codec_invalid(CODECS));
    };
    if !ENABLED.contains(&codec) {
        return Err(error_result(http::error(
            400,
            "video_codec_disabled",
            "The requested video codec is not enabled on this instance.",
        )));
    }
    Ok(codec)
}

/// A codec a profile may be created with: the reference whitelist is the
/// enabled set, so a known but disabled codec is a value error here.
fn creatable_codec(codec: &str) -> std::result::Result<&'static str, Response> {
    if let Some(found) = ENABLED.iter().copied().find(|candidate| *candidate == codec) {
        return Ok(found);
    }
    if CODECS.iter().any(|candidate| *candidate == codec) {
        return Err(error_result(http::error(
            400,
            "video_codec_disabled",
            "The requested video codec is not enabled on this instance.",
        )));
    }
    Err(codec_invalid(ENABLED))
}

fn codec_invalid(codecs: &[&str]) -> Response {
    error_result(invalid_parameter("codec", &format!("Value must be one of ({})", codecs.join(", "))))
}

fn profile_name(input: &Map<String, Value>) -> std::result::Result<String, Response> {
    let Some(value) = input.get("name") else {
        return Err(error_result(missing("name")));
    };
    let Some(name) = value.as_str() else {
        return Err(error_result(invalid_parameter("name", NAME)));
    };
    if name.chars().count() > 128 {
        return Err(error_result(invalid_parameter("name", NAME)));
    }
    if name.is_empty() {
        return Err(error_result(invalid_parameter("name", NAME_EMPTY)));
    }
    Ok(name.to_owned())
}

fn integer(value: &Value) -> Option<i32> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        .and_then(|value| i32::try_from(value).ok())
}

fn profile_ranges(input: &Map<String, Value>) -> std::result::Result<(i32, i32, i32, i32), Response> {
    let mut values = [0i32; 4];
    for (index, (name, min, max, description)) in RANGES.iter().enumerate() {
        let Some(value) = input.get(*name) else {
            return Err(error_result(missing(name)));
        };
        let Some(value) = integer(value) else {
            return Err(error_result(invalid_parameter(name, description)));
        };
        if !(*min..=*max).contains(&value) {
            return Err(error_result(invalid_parameter(name, description)));
        }
        values[index] = value;
    }
    Ok((values[0], values[1], values[2], values[3]))
}

fn not_found() -> Result<Response> {
    http::error(404, "video_profile_not_found", "Video profile with the requested ID could not be found.")
}

fn conflict() -> Result<Response> {
    http::error(
        409,
        "video_profile_already_exists",
        "A video profile with the same width, height, bitrates, and codec already exists.",
    )
}

const MODEL: &str = "json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
    'name',name,'codec',codec,'videoBitRate',video_bit_rate,'audioBitRate',audio_bit_rate,
    'width',width,'height',height)";

#[derive(Deserialize)]
struct Stored {
    response: String,
}

fn view(response: &str) -> Result<Value> {
    Ok(serde_json::from_str(response)?)
}
