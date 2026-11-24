use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, authorize_named, private_json};
use crate::{
    access::Scope,
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    http, identifiers,
};
use worker::Env;

pub(super) const READ: &[&str] = &["project.videos.profiles.read"];
pub(super) const WRITE: &[&str] = &["project.videos.profiles.write"];
const CODECS: &[&str] = &["h264", "hevc", "vp9"];
const ENABLED: &[&str] = &["h264"];

#[derive(Clone, Copy)]
pub(super) enum Route<'a> {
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
        let grant = Grant { project: target, proof: &proof, actor: &actor, scope, has_jwt: false, names: Some(names) };
        match self {
            Self::List => list(request, db, &grant).await,
            Self::Create => create(request, db, &grant).await,
            Self::Get(id) => get(db, &grant, id).await,
            Self::Update(id) => update(request, db, &grant, id).await,
            Self::Delete(id) => delete(db, &grant, id).await,
        }
    }
}

async fn list(request: &Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let page = match Page::parse(request) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let codec = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| name == "codec")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_else(|| "h264".to_owned());
    let codec = match codec_of(&codec) {
        Ok(codec) => codec,
        Err(response) => return Ok(response),
    };
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    let filter = "project_id=?1 AND codec=?2";
    let total: u32 = if page.include_total {
        db.prepare(format!("SELECT count(*) AS total FROM platform_video_profiles WHERE {filter}"))
            .bind_refs([grant.project, codec].map(D1Type::Text).iter())?
            .first::<u32>(Some("total"))
            .await?
            .unwrap_or(0)
    } else {
        0
    };
    let order = match page.order.as_str() {
        "name" => "name",
        "codec" => "codec",
        "width" => "width",
        "height" => "height",
        "videoBitRate" => "video_bit_rate",
        "audioBitRate" => "audio_bit_rate",
        "$createdAt" => "created_at",
        _ => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let direction = if page.ascending { "ASC" } else { "DESC" };
    let mut args: Vec<D1Type> = [grant.project, codec].map(D1Type::Text).into_iter().collect();
    args.push(D1Type::Integer(page.limit as i32));
    args.push(D1Type::Integer(page.offset as i32));
    let rows = db
        .prepare(format!(
            "SELECT {MODEL} AS response FROM platform_video_profiles WHERE {filter}
             ORDER BY {order} {direction},id {direction} LIMIT ?3 OFFSET ?4"
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<Stored>()?;
    let documents = rows.into_iter().map(|row| view(&row.response)).collect::<Result<Vec<_>>>()?;
    private_json(&json!({"total": total, "profiles": documents}))
}

async fn get(db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return not_found();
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
    let name = match text(request_field(&input, "name"), 128) {
        Some(name) if !name.is_empty() => name,
        _ => return invalid_parameter("name", "Value must be a non-empty string of at most 128 characters"),
    };
    let (video, audio, width, height) = match ranges(&input) {
        Ok(values) => values,
        Err(response) => return Ok(response),
    };
    let codec = match input.get("codec").and_then(Value::as_str) {
        None => "h264",
        Some(codec) => match codec_of(codec) {
            Ok(codec) => codec,
            Err(response) => return Ok(response),
        },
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
                D1Type::Text(name),
                D1Type::Text(codec),
                D1Type::Integer(video),
                D1Type::Integer(audio),
                D1Type::Integer(width),
                D1Type::Integer(height),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let event = format!("projects.{}.profiles.{id}.create", grant.project);
    let resource = format!("project.video-profile/{id}");
    let payload = json!({"$id": id, "name": name, "codec": codec}).to_string();
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'project.video-profile.create',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![insert, outbox]).await?;
    match results[0].results::<Stored>()?.into_iter().next() {
        Some(row) => Ok(private_json(&view(&row.response)?)?.with_status(201)),
        None => conflict(),
    }
}

async fn update(request: &mut Request, db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return not_found();
    };
    let input = match input_named_fields(request, &["name", "videoBitRate", "audioBitRate", "width", "height"], 16_384)
        .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let name = match text(request_field(&input, "name"), 128) {
        Some(name) if !name.is_empty() => name,
        _ => return invalid_parameter("name", "Value must be a non-empty string of at most 128 characters"),
    };
    let (video, audio, width, height) = match ranges(&input) {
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
                D1Type::Text(name),
                D1Type::Integer(video),
                D1Type::Integer(audio),
                D1Type::Integer(width),
                D1Type::Integer(height),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let event = format!("projects.{}.profiles.{id}.update", grant.project);
    let resource = format!("project.video-profile/{id}");
    let payload = json!({"$id": id, "name": name}).to_string();
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'project.video-profile.update',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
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
        return not_found();
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare("DELETE FROM platform_video_profiles WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([grant.project, id.as_ref()].map(D1Type::Text).iter())?;
    let event = format!("projects.{}.profiles.{id}.delete", grant.project);
    let resource = format!("project.video-profile/{id}");
    let payload = json!({"$id": id}).to_string();
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'project.video-profile.delete',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![delete, outbox]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return not_found();
    }
    Ok(Response::empty()?.with_status(204))
}

fn error_result(result: Result<Response>) -> Response {
    result.unwrap_or_else(|_| Response::error("An internal server error occurred.", 500).unwrap())
}

fn codec_of(codec: &str) -> std::result::Result<&str, Response> {
    if !CODECS.contains(&codec) {
        return Err(error_result(http::error(
            400,
            "general_argument_invalid",
            &format!("Value must be one of ({})", CODECS.join(", ")),
        )));
    }
    if !ENABLED.contains(&codec) {
        return Err(error_result(http::error(
            400,
            "video_codec_disabled",
            "The requested video codec is not enabled on this instance.",
        )));
    }
    Ok(codec)
}

fn request_field<'a>(input: &'a serde_json::Map<String, Value>, field: &str) -> &'a Value {
    input.get(field).unwrap_or(&Value::Null)
}

fn text<'a>(value: &'a Value, max: usize) -> Option<&'a str> {
    value.as_str().filter(|text| text.chars().count() <= max)
}

fn integer(value: &Value) -> Option<i32> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        .and_then(|value| i32::try_from(value).ok())
}

fn ranges(input: &serde_json::Map<String, Value>) -> std::result::Result<(i32, i32, i32, i32), Response> {
    let mut values = Vec::new();
    for (field, min, max) in
        [("videoBitRate", 32, 20_000), ("audioBitRate", 32, 512), ("width", 16, 4_320), ("height", 16, 4_320)]
    {
        let Some(value) = integer(request_field(input, field)) else {
            return Err(error_result(invalid_parameter(field, "Value must be a valid integer")));
        };
        if !(min..=max).contains(&value) {
            return Err(error_result(invalid_parameter(field, &format!("Value must be between {min} and {max}"))));
        }
        values.push(value);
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

struct Page {
    limit: usize,
    offset: usize,
    include_total: bool,
    ascending: bool,
    order: String,
}

impl Page {
    fn parse(request: &Request) -> std::result::Result<Self, ()> {
        let url = request.url().map_err(|_| ())?;
        let mut page = Self { limit: 100, offset: 0, include_total: true, ascending: true, order: "height".to_owned() };
        let mut queries = 0;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "total" => {
                    page.include_total = match value.as_ref() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(()),
                    };
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > 100 || value.len() > 4096 {
                        return Err(());
                    }
                    let query: Wire = serde_json::from_str(&value).map_err(|_| ())?;
                    match query.method.as_str() {
                        "limit" => page.limit = query.integer(1)?,
                        "offset" => page.offset = query.integer(0)?,
                        "orderAsc" => {
                            page.order = query.attribute.ok_or(())?;
                            page.ascending = true;
                        }
                        "orderDesc" => {
                            page.order = query.attribute.ok_or(())?;
                            page.ascending = false;
                        }
                        _ => return Err(()),
                    }
                }
                _ => (),
            }
        }
        Ok(page)
    }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    values: Vec<Value>,
    #[serde(default)]
    attribute: Option<String>,
}

impl Wire {
    fn integer(&self, default: i64) -> std::result::Result<usize, ()> {
        match self.values.first() {
            None => usize::try_from(default).map_err(|_| ()),
            Some(value) => {
                let value = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())).ok_or(())?;
                usize::try_from(value).map_err(|_| ())
            }
        }
    }
}
