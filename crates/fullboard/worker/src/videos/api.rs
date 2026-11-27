use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    account::{input_with_limit, invalid_parameter},
    collections::decode_id,
    databases::valid_id,
    http, identifiers, permissions,
};

use super::{
    data,
    model::{self, Actor},
    query::{self, Entity, Page},
    storage,
};

macro_rules! handle {
    ($expression:expr) => {{
        match $expression {
            Ok(value) => value,
            Err(response) => return Ok(response),
        }
    }};
}

macro_rules! uid {
    ($value:expr, $field:literal) => {{
        match decode_id($value) {
            Some(id) => id.into_owned(),
            None => return invalid_parameter($field, "Value must be a valid UID"),
        }
    }};
}

struct Rate {
    limit: i64,
    remaining: i64,
    reset: i64,
}

#[derive(Deserialize)]
struct CountRow {
    total: i64,
}

#[derive(Deserialize)]
struct RateRow {
    total: i64,
    oldest: i64,
}

#[derive(Deserialize)]
struct ProfileRow {
    codec: String,
    width: i64,
    height: i64,
    video_bit_rate: i64,
    audio_bit_rate: i64,
}

#[derive(Deserialize)]
struct CaptionSourceRow {
    bucket_id: String,
    file_object_key: String,
}

#[derive(Deserialize)]
struct DefaultRow {
    id: String,
    file_id: String,
    code: String,
}

#[derive(Deserialize)]
struct VideoGuard {
    timeline_status: String,
    updated_at_ms: i64,
}

#[derive(Deserialize)]
struct RenditionGuard {
    status: String,
    updated_at_ms: i64,
}

async fn body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    match input_with_limit::<Map<String, Value>>(request, 1_048_576).await? {
        Ok(body) => Ok(Ok(body)),
        Err(response) => Ok(Err(response)),
    }
}

fn argument_error(field: &str, message: &str) -> Response {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param: {message}"))
        .expect("static error response")
}

fn optional_string<'a>(body: &'a Map<String, Value>, field: &str) -> std::result::Result<Option<&'a str>, Response> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(argument_error(field, "Value must be a string")),
    }
}

fn required_string<'a>(body: &'a Map<String, Value>, field: &str) -> std::result::Result<&'a str, Response> {
    match optional_string(body, field) {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Err(argument_error(field, "Value is required")),
        Err(response) => Err(response),
    }
}

fn optional_bool(body: &Map<String, Value>, field: &str) -> std::result::Result<Option<bool>, Response> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::String(value)) if value == "true" || value == "1" => Ok(Some(true)),
        Some(Value::String(value)) if value == "false" || value == "0" => Ok(Some(false)),
        _ => Err(argument_error(field, "Value must be a valid boolean")),
    }
}

fn document_permissions(
    body: &Map<String, Value>,
    actor: &Actor,
) -> std::result::Result<Option<Vec<String>>, Response> {
    match body.get("permissions") {
        None | Some(Value::Null) => Ok(None),
        Some(value @ Value::Array(_)) => match model::aggregate_permissions(Some(value), actor) {
            Ok(permissions) => Ok(permissions),
            Err(model::GrantError::Invalid) => {
                Err(argument_error("permissions", "Value must be a valid permissions array"))
            }
            Err(model::GrantError::Forbidden) => {
                Err(http::error(401, "user_unauthorized", &permissions::ungranted_roles_message(&actor.roles))
                    .expect("static error response"))
            }
        },
        _ => Err(argument_error("permissions", "Value must be an array")),
    }
}

fn valid_id_param(value: &str, field: &str) -> std::result::Result<(), Response> {
    if valid_id(value) { Ok(()) } else { Err(argument_error(field, "Value must be a valid UID")) }
}

async fn next_sequence(db: &D1Database, project: &str, kind: &str) -> Result<i64> {
    db.prepare(
        "INSERT INTO platform_video_sequences (project_id, kind, last_sequence) VALUES (?1, ?2, 1)
         ON CONFLICT (project_id, kind) DO UPDATE
         SET last_sequence = platform_video_sequences.last_sequence + 1
         RETURNING last_sequence",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(kind)].iter())?
    .first::<i64>(Some("last_sequence"))
    .await?
    .ok_or_else(|| worker::Error::RustError("video sequence allocation returned no row".to_owned()))
}

#[derive(Clone, Copy)]
enum RateKind {
    Video,
    Rendition,
    Caption,
}

async fn rate_limit(
    db: &D1Database,
    project: &str,
    kind: RateKind,
    video_id: Option<&str>,
    limit: i64,
    enforce: bool,
) -> Result<(Rate, bool)> {
    let now = Date::now().as_millis() as i64;
    let cutoff = (now - model::ENCODE_PERIOD_MS).to_string();
    let (table, condition, cutoff_parameter) = match kind {
        RateKind::Video => ("platform_videos", "project_id = ?1", 2),
        RateKind::Rendition => ("platform_video_renditions", "project_id = ?1 AND video_id = ?2", 3),
        RateKind::Caption => ("platform_video_captions", "project_id = ?1 AND video_id = ?2", 3),
    };
    let sql = format!(
        "SELECT count(*) AS total, coalesce(min(created_at_ms), 0) AS oldest FROM {table}
         WHERE {condition} AND created_at_ms >= ?{cutoff_parameter}"
    );
    let mut args = vec![D1Type::Text(project)];
    if let Some(video_id) = video_id {
        args.push(D1Type::Text(video_id));
    }
    args.push(D1Type::Text(&cutoff));
    let row =
        db.prepare(sql).bind_refs(&args)?.first::<RateRow>(None).await?.unwrap_or(RateRow { total: 0, oldest: 0 });
    let remaining = (limit - row.total - i64::from(enforce)).max(0);
    let reset = if row.total == 0 { 0 } else { ((row.oldest + model::ENCODE_PERIOD_MS - now).max(0) + 999) / 1_000 };
    let limited = enforce && row.total >= limit;
    Ok((Rate { limit, remaining, reset }, limited))
}

fn apply_rate(response: &mut Response, rate: &Rate) -> Result<()> {
    let headers = response.headers_mut();
    headers.set("X-RateLimit-Limit", &rate.limit.to_string())?;
    headers.set("X-RateLimit-Remaining", &rate.remaining.to_string())?;
    headers.set("X-RateLimit-Reset", &rate.reset.to_string())?;
    Ok(())
}

fn rate_limited(rate: &Rate) -> Result<Response> {
    let mut response = http::error(
        429,
        "general_rate_limit_exceeded",
        "Rate limit for the current endpoint has been exceeded. Please try again after some time.",
    )?;
    apply_rate(&mut response, rate)?;
    Ok(response)
}

pub(super) async fn create_video(request: &mut Request, env: &Env, actor: &Actor) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let bucket_id = handle!(required_string(&body, "bucketId"));
    if let Err(response) = valid_id_param(bucket_id, "bucketId") {
        return Ok(response);
    }
    let file_id = handle!(required_string(&body, "fileId"));
    if let Err(response) = valid_id_param(file_id, "fileId") {
        return Ok(response);
    }
    let source = match storage::source_file(&db, actor, bucket_id, file_id).await? {
        Ok(source) => source,
        Err(error) => return error.response(),
    };
    if source.maximum_file_size > 0 && source.size > source.maximum_file_size {
        return storage::FileError::TooLarge.response();
    }
    if !model::source_mime_supported(&source.mime_type) {
        return http::error(400, "video_not_valid", "The requested file is not a valid video or audio file.");
    }
    let requested_name = handle!(optional_string(&body, "name")).unwrap_or("");
    if requested_name.len() > 2_048 {
        return invalid_parameter("name", "Value must be at most 2048 characters");
    }
    let name = if requested_name.is_empty() { source.name.clone() } else { requested_name.to_owned() };
    let permissions = match handle!(document_permissions(&body, actor)) {
        Some(permissions) => permissions,
        None => model::default_permissions(actor),
    };
    let (rate, limited) =
        rate_limit(&db, &actor.project, RateKind::Video, None, model::VIDEO_LIMIT, model::abuse_enabled(env)).await?;
    if limited {
        return rate_limited(&rate);
    }

    let id = identifiers::unique()?;
    let sequence = next_sequence(&db, &actor.project, "video").await?;
    let (created_at, created_at_ms) = model::now()?;
    let document = json!({
        "$id": id,
        "$createdAt": created_at,
        "$updatedAt": created_at,
        "$permissions": permissions,
        "bucketId": source.bucket_id,
        "fileId": source.file_id,
        "name": name,
        "size": source.size,
        "format": "",
        "duration": 0,
        "width": 0,
        "height": 0,
        "aspectRatio": "",
        "videoCodec": "",
        "videoFormat": "",
        "videoFormatProfile": "",
        "videoBitRate": 0,
        "videoFrameRate": "",
        "videoFrameRateMode": "",
        "audioCodec": "",
        "audioFormat": "",
        "audioBitRate": 0,
        "audioSampleRate": "",
        "timelineStatus": "pending",
        "timelineError": ""
    });
    let response = serde_json::to_string(&document)?;
    let search = format!("{} {}", source.file_id, name);
    db.prepare(
        "INSERT INTO platform_videos (
            project_id, id, sequence, revision, bucket_id, file_id, name, size, format, duration,
            width, height, video_codec, video_bit_rate, audio_codec, audio_bit_rate,
            timeline_status, search, created_at, updated_at, created_at_ms, updated_at_ms, response
         ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, '', 0, 0, 0, '', 0, '', 0,
                   'pending', ?8, ?9, ?9, ?10, ?10, ?11)",
    )
    .bind_refs(
        [
            D1Type::Text(&actor.project),
            D1Type::Text(&id),
            model::number(sequence),
            D1Type::Text(&source.bucket_id),
            D1Type::Text(&source.file_id),
            D1Type::Text(&name),
            model::number(i64::try_from(source.size).unwrap_or(i64::MAX)),
            D1Type::Text(&search),
            D1Type::Text(&created_at),
            model::number(created_at_ms),
            D1Type::Text(&response),
        ]
        .iter(),
    )?
    .run()
    .await?;
    let mut response = http::json_response(&document)?.with_status(201);
    apply_rate(&mut response, &rate)?;
    Ok(response)
}

pub(super) async fn get_video(env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let db = env.d1("PLATFORM")?;
    match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => http::json_response(&video),
        Err(response) => Ok(response),
    }
}

pub(super) async fn list_videos(request: &Request, env: &Env, actor: &Actor) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let acl = if actor.is_key() { None } else { Some(actor.roles.as_slice()) };
    let page = query::read(request, &db, Entity::Videos, &[&actor.project], acl).await?;
    match page {
        Page::Rows { total, documents } => http::json_response(&json!({ "total": total, "videos": documents })),
        Page::Rejected(response) => Ok(response),
    }
}

pub(super) async fn update_video(request: &mut Request, env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let name = handle!(required_string(&body, "name"));
    if name.len() > 2_048 {
        return invalid_parameter("name", "Value must be at most 2048 characters");
    }
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let permissions = handle!(document_permissions(&body, actor)).unwrap_or_else(|| {
        video["$permissions"]
            .as_array()
            .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    });
    let (updated_at, updated_at_ms) = model::now()?;
    let search = format!("{} {}", model::text(&video, "fileId"), name);
    // `search` is a column, not part of the Video model the reference returns.
    let patch = json!({
        "name": name,
        "$permissions": permissions,
        "$updatedAt": updated_at
    });
    let patch = serde_json::to_string(&patch)?;
    let updated = db
        .prepare(
            "UPDATE platform_videos
             SET response = json_patch(response, ?3), name = ?4, search = ?5,
                 revision = revision + 1, updated_at = ?6, updated_at_ms = ?7
             WHERE project_id = ?1 AND id = ?2
             RETURNING response",
        )
        .bind_refs(
            [
                D1Type::Text(&actor.project),
                D1Type::Text(&video_id),
                D1Type::Text(&patch),
                D1Type::Text(name),
                D1Type::Text(&search),
                D1Type::Text(&updated_at),
                model::number(updated_at_ms),
            ]
            .iter(),
        )?
        .first::<String>(Some("response"))
        .await?;
    match updated {
        Some(updated) => http::json_response(&serde_json::from_str::<Value>(&updated)?),
        None => http::error(404, "video_not_found", "Video with the requested ID could not be found."),
    }
}

pub(super) async fn delete_video(env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_delete(actor, &video)? {
        return Ok(response);
    }
    let cutoff = Date::now().as_millis() as i64 - model::retention_ms(env);
    let row = db
        .prepare(
            "SELECT count(*) AS total FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND status IN ('started', 'ended') AND updated_at_ms > ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), model::number(cutoff)].iter())?
        .first::<CountRow>(None)
        .await?
        .unwrap_or(CountRow { total: 0 });
    if row.total > 0 {
        return http::error(
            409,
            "video_rendition_in_progress",
            "Cannot delete a video or rendition while a rendition is still being encoded. \
             Wait for the job to finish, or wait until a stuck rendition is older than the retention window.",
        );
    }
    let timeline = db
        .prepare("SELECT timeline_status, updated_at_ms FROM platform_videos WHERE project_id = ?1 AND id = ?2")
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id)].iter())?
        .first::<VideoGuard>(None)
        .await?;
    if timeline.is_some_and(|guard| guard.timeline_status == model::STATUS_STARTED && guard.updated_at_ms > cutoff) {
        return http::error(
            409,
            "video_timeline_in_progress",
            "Cannot delete a video while its timeline is being generated. \
             Wait for the job to finish, or wait until a stuck timeline is older than the retention window.",
        );
    }
    let deleted = db
        .prepare("DELETE FROM platform_videos WHERE project_id = ?1 AND id = ?2 RETURNING id")
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id)].iter())?
        .first::<String>(Some("id"))
        .await?;
    if deleted.is_none() {
        return http::error(500, "general_server_error", "Failed to remove video from DB");
    }
    Ok(Response::empty()?.with_status(204))
}

pub(super) async fn list_renditions(request: &Request, env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let page = query::read(request, &db, Entity::Renditions, &[&actor.project, &video_id], None).await?;
    match page {
        Page::Rows { total, documents } => http::json_response(&json!({ "total": total, "renditions": documents })),
        Page::Rejected(response) => Ok(response),
    }
}

pub(super) async fn create_rendition(request: &mut Request, env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let profile_id = handle!(required_string(&body, "profileId"));
    if let Err(response) = valid_id_param(profile_id, "profileId") {
        return Ok(response);
    }
    let output = handle!(required_string(&body, "output"));
    if !model::OUTPUTS.contains(&output) {
        return invalid_parameter("output", "Value must be one of: hls, dash, cmaf");
    }
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let Some(profile) = db
        .prepare(
            "SELECT codec, width, height, video_bit_rate, audio_bit_rate FROM platform_video_profiles
             WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(profile_id)].iter())?
        .first::<ProfileRow>(None)
        .await?
    else {
        return http::error(404, "video_profile_not_found", "Video profile with the requested ID could not be found.");
    };
    if !(model::MIN_DIMENSION..=model::MAX_DIMENSION).contains(&profile.width)
        || !(model::MIN_DIMENSION..=model::MAX_DIMENSION).contains(&profile.height)
    {
        return invalid_parameter("profileId", "Profile dimensions must be between 16 and 4320 pixels");
    }
    if !(model::MIN_VIDEO_BITRATE..=model::MAX_VIDEO_BITRATE).contains(&profile.video_bit_rate) {
        return invalid_parameter("profileId", "Profile video bitrate must be between 32 and 20000 kbps");
    }
    if !(model::MIN_AUDIO_BITRATE..=model::MAX_AUDIO_BITRATE).contains(&profile.audio_bit_rate) {
        return invalid_parameter("profileId", "Profile audio bitrate must be between 32 and 512 kbps");
    }
    let Some(codec) = model::codec(&profile.codec) else {
        return http::error(400, "video_codec_disabled", "The requested video codec is not enabled on this instance.");
    };
    if !codec.enabled {
        return http::error(400, "video_codec_disabled", "The requested video codec is not enabled on this instance.");
    }
    if !codec.outputs.contains(&output) {
        return http::error(
            400,
            "video_codec_output_unsupported",
            "The requested output format is not supported for this video codec.",
        );
    }
    let codec = codec.id;
    let existing = db
        .prepare(
            "SELECT count(*) AS total FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND profile_id = ?3 AND output = ?4",
        )
        .bind_refs(
            [D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(profile_id), D1Type::Text(output)]
                .iter(),
        )?
        .first::<CountRow>(None)
        .await?
        .unwrap_or(CountRow { total: 0 });
    if existing.total > 0 {
        return http::error(
            409,
            "video_rendition_already_exists",
            "A rendition with the same profile and output already exists for this video. \
             Delete it before creating again.",
        );
    }
    let (rate, limited) = rate_limit(
        &db,
        &actor.project,
        RateKind::Rendition,
        Some(&video_id),
        model::RENDITION_LIMIT,
        model::abuse_enabled(env),
    )
    .await?;
    if limited {
        return rate_limited(&rate);
    }

    let id = identifiers::unique()?;
    let sequence = next_sequence(&db, &actor.project, "rendition").await?;
    let (created_at, created_at_ms) = model::now()?;
    let name = format!("{}X{}@{}", profile.width, profile.height, profile.video_bit_rate + profile.audio_bit_rate);
    let document = json!({
        "$id": id,
        "$createdAt": created_at,
        "$updatedAt": created_at,
        "videoId": video_id,
        "profileId": profile_id,
        "name": name,
        "startedAt": "",
        "endedAt": "",
        "width": profile.width,
        "height": profile.height,
        "videoBitRate": profile.video_bit_rate,
        "audioBitRate": profile.audio_bit_rate,
        "targetDuration": "",
        "status": "pending",
        "error": "",
        "progress": "0",
        "output": output,
        "codec": codec
    });
    let response = serde_json::to_string(&document)?;
    db.prepare(
        "INSERT INTO platform_video_renditions (
            project_id, id, sequence, revision, video_id, profile_id, output, codec, status, name,
            width, height, video_bit_rate, audio_bit_rate, progress, target_duration, size, metadata,
            started_at, ended_at, created_at, updated_at, created_at_ms, updated_at_ms, response
         ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, 'pending', ?8,
                   ?9, ?10, ?11, ?12, '0', '', 0, '{}', '', '', ?13, ?13, ?14, ?14, ?15)",
    )
    .bind_refs(
        [
            D1Type::Text(&actor.project),
            D1Type::Text(&id),
            model::number(sequence),
            D1Type::Text(&video_id),
            D1Type::Text(profile_id),
            D1Type::Text(output),
            D1Type::Text(codec),
            D1Type::Text(&name),
            model::number(profile.width),
            model::number(profile.height),
            model::number(profile.video_bit_rate),
            model::number(profile.audio_bit_rate),
            D1Type::Text(&created_at),
            model::number(created_at_ms),
            D1Type::Text(&response),
        ]
        .iter(),
    )?
    .run()
    .await?;
    let mut response = http::json_response(&document)?.with_status(202);
    apply_rate(&mut response, &rate)?;
    Ok(response)
}

pub(super) async fn get_rendition(env: &Env, actor: &Actor, video_raw: &str, rendition_raw: &str) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let rendition_id = uid!(rendition_raw, "renditionId");
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    match data::rendition(&db, &actor.project, &video_id, &rendition_id).await? {
        Some(rendition) => http::json_response(&rendition),
        None => {
            http::error(404, "video_rendition_not_found", "Video rendition with the requested ID could not be found.")
        }
    }
}

pub(super) async fn delete_rendition(
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    rendition_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let rendition_id = uid!(rendition_raw, "renditionId");
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let Some(rendition) = db
        .prepare(
            "SELECT status, updated_at_ms FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&rendition_id)].iter())?
        .first::<RenditionGuard>(None)
        .await?
    else {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    };
    if model::rendition_in_progress(&rendition.status) {
        let cutoff = Date::now().as_millis() as i64 - model::retention_ms(env);
        if rendition.updated_at_ms > cutoff {
            return http::error(
                409,
                "video_rendition_in_progress",
                "Cannot delete a video or rendition while a rendition is still being encoded. \
                 Wait for the job to finish, or wait until a stuck rendition is older than the retention window.",
            );
        }
    }
    let deleted = db
        .prepare(
            "DELETE FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3 RETURNING id",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&rendition_id)].iter())?
        .first::<String>(Some("id"))
        .await?;
    if deleted.is_none() {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    }
    Ok(Response::empty()?.with_status(204))
}

pub(super) async fn list_captions(request: &Request, env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let page = query::read(request, &db, Entity::Captions, &[&actor.project, &video_id], None).await?;
    match page {
        Page::Rows { total, documents } => http::json_response(&json!({ "total": total, "captions": documents })),
        Page::Rejected(response) => Ok(response),
    }
}

fn valid_caption_name(name: &str) -> bool {
    name.len() <= 128
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, ' ' | '-' | '.' | ',' | '(' | ')' | '_' | '\'')
        })
}

pub(super) async fn create_caption(request: &mut Request, env: &Env, actor: &Actor, raw: &str) -> Result<Response> {
    let video_id = uid!(raw, "videoId");
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let bucket_id = handle!(required_string(&body, "bucketId"));
    if let Err(response) = valid_id_param(bucket_id, "bucketId") {
        return Ok(response);
    }
    let file_id = handle!(required_string(&body, "fileId"));
    if let Err(response) = valid_id_param(file_id, "fileId") {
        return Ok(response);
    }
    let name = handle!(required_string(&body, "name"));
    if !valid_caption_name(name) {
        return invalid_parameter("name", "Allowed characters: a-z, A-Z, 0-9, space, and - . , ( ) _ '");
    }
    let code = handle!(required_string(&body, "code"));
    if !model::valid_caption_code(code) {
        return http::error(
            400,
            "video_language_code_not_valid",
            "The caption language code is not a valid ISO 639-2 code.",
        );
    }
    let default = handle!(optional_bool(&body, "default")).unwrap_or(false);
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let source = match storage::source_file(&db, actor, bucket_id, file_id).await? {
        Ok(source) => source,
        Err(error) => return error.response(),
    };
    if !model::CAPTION_MIME_TYPES.contains(&source.mime_type.as_str()) {
        return http::error(400, "video_caption_not_valid", "The requested file is not a valid caption file.");
    }
    let (rate, limited) = rate_limit(
        &db,
        &actor.project,
        RateKind::Caption,
        Some(&video_id),
        model::CAPTION_LIMIT,
        model::abuse_enabled(env),
    )
    .await?;
    if limited {
        return rate_limited(&rate);
    }

    let id = identifiers::unique()?;
    let sequence = next_sequence(&db, &actor.project, "caption").await?;
    let (created_at, created_at_ms) = model::now()?;
    let document = json!({
        "$id": id,
        "$createdAt": created_at,
        "$updatedAt": created_at,
        "videoId": video_id,
        "bucketId": source.bucket_id,
        "fileId": source.file_id,
        "name": name,
        "code": code,
        "default": default,
        "embedded": false,
        "targetDuration": "",
        "status": "pending",
        "error": ""
    });
    let response = serde_json::to_string(&document)?;
    db.prepare(
        "INSERT INTO platform_video_captions (
            project_id, id, sequence, revision, video_id, bucket_id, file_id, file_object_key,
            name, code, default_flag, status, target_duration, size, path, error,
            created_at, updated_at, created_at_ms, updated_at_ms, response
         ) VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', '', 0, '', '',
                   ?11, ?11, ?12, ?12, ?13)",
    )
    .bind_refs(
        [
            D1Type::Text(&actor.project),
            D1Type::Text(&id),
            model::number(sequence),
            D1Type::Text(&video_id),
            D1Type::Text(&source.bucket_id),
            D1Type::Text(&source.file_id),
            D1Type::Text(&source.object_key),
            D1Type::Text(name),
            D1Type::Text(code),
            model::number(i64::from(default)),
            D1Type::Text(&created_at),
            model::number(created_at_ms),
            D1Type::Text(&response),
        ]
        .iter(),
    )?
    .run()
    .await?;

    if default {
        clear_default(&db, &actor.project, &video_id, &id).await?;
    } else {
        take_default_from_embedded(&db, &actor.project, &video_id, &id, code).await?;
    }

    let document = data::caption(&db, &actor.project, &video_id, &id).await?.unwrap_or(document);
    let mut response = http::json_response(&document)?.with_status(201);
    apply_rate(&mut response, &rate)?;
    Ok(response)
}

async fn clear_default(db: &D1Database, project: &str, video_id: &str, caption_id: &str) -> Result<()> {
    let (updated_at, updated_at_ms) = model::now()?;
    db.prepare(
        "UPDATE platform_video_captions
         SET default_flag = 0, response = json_set(response, '$.default', json('false'), '$.\"$updatedAt\"', ?3),
             revision = revision + 1, updated_at = ?3, updated_at_ms = ?4
         WHERE project_id = ?1 AND video_id = ?2 AND id <> ?5 AND default_flag = 1",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(video_id),
            D1Type::Text(&updated_at),
            model::number(updated_at_ms),
            D1Type::Text(caption_id),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

async fn take_default_from_embedded(
    db: &D1Database,
    project: &str,
    video_id: &str,
    caption_id: &str,
    code: &str,
) -> Result<()> {
    let current = db
        .prepare(
            "SELECT id, file_id, code FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND default_flag = 1 LIMIT 1",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(video_id)].iter())?
        .first::<DefaultRow>(None)
        .await?;
    let Some(current) = current else { return Ok(()) };
    if !current.file_id.is_empty() || current.code != code || current.id == caption_id {
        return Ok(());
    }
    let (updated_at, updated_at_ms) = model::now()?;
    db.batch(vec![
        db.prepare(
            "UPDATE platform_video_captions
             SET default_flag = 0, response = json_set(response, '$.default', json('false'), '$.\"$updatedAt\"', ?3),
                 revision = revision + 1, updated_at = ?3, updated_at_ms = ?4
             WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs(
            [D1Type::Text(project), D1Type::Text(&current.id), D1Type::Text(&updated_at), model::number(updated_at_ms)]
                .iter(),
        )?,
        db.prepare(
            "UPDATE platform_video_captions
             SET default_flag = 1, response = json_set(response, '$.default', json('true'), '$.\"$updatedAt\"', ?3),
                 revision = revision + 1, updated_at = ?3, updated_at_ms = ?4
             WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs(
            [D1Type::Text(project), D1Type::Text(caption_id), D1Type::Text(&updated_at), model::number(updated_at_ms)]
                .iter(),
        )?,
    ])
    .await?;
    Ok(())
}

pub(super) async fn update_caption(
    request: &mut Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    caption_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let caption_id = uid!(caption_raw, "captionId");
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let name = handle!(optional_string(&body, "name"));
    if let Some(name) = name
        && !valid_caption_name(name)
    {
        return invalid_parameter("name", "Allowed characters: a-z, A-Z, 0-9, space, and - . , ( ) _ '");
    }
    let code = handle!(optional_string(&body, "code"));
    if let Some(code) = code
        && !code.is_empty()
        && !model::valid_caption_code(code)
    {
        return http::error(
            400,
            "video_language_code_not_valid",
            "The caption language code is not a valid ISO 639-2 code.",
        );
    }
    let default = handle!(optional_bool(&body, "default"));
    let bucket_id = handle!(optional_string(&body, "bucketId")).unwrap_or("");
    let file_id = handle!(optional_string(&body, "fileId")).unwrap_or("");
    if bucket_id.is_empty() != file_id.is_empty() {
        return http::error(
            400,
            "general_argument_invalid",
            "bucketId and fileId must be provided together to replace a caption file.",
        );
    }
    let replace_source = !bucket_id.is_empty();
    if replace_source {
        if let Err(response) = valid_id_param(bucket_id, "bucketId") {
            return Ok(response);
        }
        if let Err(response) = valid_id_param(file_id, "fileId") {
            return Ok(response);
        }
    }
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let Some(caption) = data::caption(&db, &actor.project, &video_id, &caption_id).await? else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };
    let Some(current) = db
        .prepare(
            "SELECT bucket_id, file_object_key FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&caption_id)].iter())?
        .first::<CaptionSourceRow>(None)
        .await?
    else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };

    let mut source_change = None;
    let mut source_changed = false;
    if replace_source {
        let source = match storage::source_file(&db, actor, bucket_id, file_id).await? {
            Ok(source) => source,
            Err(error) => return error.response(),
        };
        if !model::CAPTION_MIME_TYPES.contains(&source.mime_type.as_str()) {
            return http::error(400, "video_caption_not_valid", "The requested file is not a valid caption file.");
        }
        source_changed = current.bucket_id != source.bucket_id || current.file_object_key != source.object_key;
        source_change = Some(source);
    }
    let mut rate_headers = None;
    if source_changed {
        let (rate, limited) = rate_limit(
            &db,
            &actor.project,
            RateKind::Caption,
            Some(&video_id),
            model::CAPTION_LIMIT,
            model::abuse_enabled(env),
        )
        .await?;
        if limited {
            return rate_limited(&rate);
        }
        rate_headers = Some(rate);
    }

    let next_name = match name.filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        None => model::text(&caption, "name"),
    };
    let next_code = match code.filter(|code| !code.is_empty()) {
        Some(code) => code.to_owned(),
        None => model::text(&caption, "code"),
    };
    let next_default = default.unwrap_or_else(|| model::boolean(&caption, "default"));
    let next_bucket =
        source_change.as_ref().map_or_else(|| current.bucket_id.clone(), |source| source.bucket_id.clone());
    let next_file =
        source_change.as_ref().map_or_else(|| model::text(&caption, "fileId"), |source| source.file_id.clone());
    let next_object =
        source_change.as_ref().map_or(current.file_object_key.clone(), |source| source.object_key.clone());
    let embedded = next_file.is_empty();
    let (updated_at, updated_at_ms) = model::now()?;
    let patch = json!({
        "name": next_name,
        "code": next_code,
        "default": next_default,
        "bucketId": next_bucket,
        "fileId": next_file,
        "$updatedAt": updated_at
    });
    let patch = serde_json::to_string(&patch)?;
    let (status, target_duration, path, error): (String, String, String, String) = if source_changed {
        (model::STATUS_PENDING.to_owned(), String::new(), String::new(), String::new())
    } else {
        (
            model::text(&caption, "status"),
            model::text(&caption, "targetDuration"),
            String::new(),
            model::text(&caption, "error"),
        )
    };
    let updated = db
        .prepare(
            "UPDATE platform_video_captions
             SET response = json_patch(response, ?3), name = ?4, code = ?5, default_flag = ?6,
                 status = ?7, target_duration = ?8, path = ?9, error = ?10,
                 bucket_id = ?11, file_id = ?12, file_object_key = ?13,
                 revision = revision + 1, updated_at = ?14, updated_at_ms = ?15
             WHERE project_id = ?1 AND id = ?2 AND video_id = ?16
             RETURNING response",
        )
        .bind_refs(
            [
                D1Type::Text(&actor.project),
                D1Type::Text(&caption_id),
                D1Type::Text(&patch),
                D1Type::Text(&next_name),
                D1Type::Text(&next_code),
                model::number(i64::from(next_default)),
                D1Type::Text(&status),
                D1Type::Text(&target_duration),
                D1Type::Text(&path),
                D1Type::Text(&error),
                D1Type::Text(&next_bucket),
                D1Type::Text(&next_file),
                D1Type::Text(&next_object),
                D1Type::Text(&updated_at),
                model::number(updated_at_ms),
                D1Type::Text(&video_id),
            ]
            .iter(),
        )?
        .first::<String>(Some("response"))
        .await?;
    let Some(updated) = updated else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };
    if next_default {
        clear_default(&db, &actor.project, &video_id, &caption_id).await?;
    }
    let mut document: Value = serde_json::from_str(&updated)?;
    document["embedded"] = Value::Bool(embedded);
    let mut response = http::json_response(&document)?;
    if let Some(rate) = &rate_headers {
        apply_rate(&mut response, rate)?;
    }
    Ok(response)
}

pub(super) async fn delete_caption(env: &Env, actor: &Actor, video_raw: &str, caption_raw: &str) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let caption_id = uid!(caption_raw, "captionId");
    let db = env.d1("PLATFORM")?;
    let video = match data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        Ok(video) => video,
        Err(response) => return Ok(response),
    };
    if let Err(response) = data::can_write(actor, &video)? {
        return Ok(response);
    }
    let Some(_caption) = data::caption(&db, &actor.project, &video_id, &caption_id).await? else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };
    let mut deleted = db
        .prepare(
            "DELETE FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3 AND status <> 'started' RETURNING id",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&caption_id)].iter())?
        .first::<String>(Some("id"))
        .await?;
    if deleted.is_none() {
        let cutoff = Date::now().as_millis() as i64 - model::retention_ms(env);
        deleted = db
            .prepare(
                "DELETE FROM platform_video_captions
                 WHERE project_id = ?1 AND video_id = ?2 AND id = ?3 AND status = 'started'
                   AND updated_at_ms <= ?4 RETURNING id",
            )
            .bind_refs(
                [
                    D1Type::Text(&actor.project),
                    D1Type::Text(&video_id),
                    D1Type::Text(&caption_id),
                    model::number(cutoff),
                ]
                .iter(),
            )?
            .first::<String>(Some("id"))
            .await?;
    }
    if deleted.is_none() {
        let exists = db
            .prepare(
                "SELECT count(*) AS total FROM platform_video_captions
                 WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
            )
            .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&caption_id)].iter())?
            .first::<CountRow>(None)
            .await?
            .unwrap_or(CountRow { total: 0 });
        if exists.total == 0 {
            return http::error(
                404,
                "video_caption_not_found",
                "Video caption with the requested ID could not be found.",
            );
        }
        return http::error(
            409,
            "video_caption_in_progress",
            "Cannot delete a caption while it is processing. \
             Wait for the job to finish, or wait until a stuck caption is older than the retention window.",
        );
    }
    Ok(Response::empty()?.with_status(204))
}

pub(super) fn list_codecs() -> Result<Response> {
    let codecs = model::CODECS
        .iter()
        .filter(|codec| codec.enabled)
        .map(|codec| {
            json!({
                "$id": codec.id,
                "name": codec.name,
                "outputs": codec.outputs
            })
        })
        .collect::<Vec<_>>();
    http::json_response(&json!({ "total": codecs.len(), "codecs": codecs }))
}
