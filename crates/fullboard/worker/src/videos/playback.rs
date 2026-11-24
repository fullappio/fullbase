use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{collections::decode_id, http};

use super::{
    data::{self, SegmentOwner},
    model::{self, Actor},
    storage,
};

macro_rules! uid {
    ($value:expr, $field:literal) => {{
        match decode_id($value) {
            Some(id) => id.into_owned(),
            None => return crate::account::invalid_parameter($field, "Value must be a valid UID"),
        }
    }};
}

#[derive(Deserialize)]
struct CountRow {
    total: i64,
}

#[derive(Deserialize)]
struct TimelinePath {
    path: String,
}

#[derive(Deserialize)]
struct TimelineRow {
    path: String,
    name: String,
}

#[derive(Deserialize)]
struct CaptionRow {
    path: String,
    target_duration: String,
    status: String,
    updated_at: String,
    file_id: String,
    size: i64,
}

#[derive(Deserialize)]
struct SegmentRow {
    path: String,
    file_name: String,
}

#[derive(Deserialize)]
struct PlaybackRendition {
    target_duration: String,
    status: String,
    output: String,
}

#[derive(Deserialize)]
struct RenditionStatus {
    status: String,
    output: String,
}

const MANIFEST_CACHE: &str = "no-store, no-cache, must-revalidate";
const THUMBNAIL_CACHE: &str = "private, max-age=2592000";
const SEGMENT_CACHE: &str = "private, max-age=31536000, immutable";
const CAPTION_CACHE: &str = "private, max-age=300";

fn argument_error(field: &str, message: &str) -> Response {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param: {message}"))
        .expect("static error response")
}

fn valid_output(output: &str) -> std::result::Result<(), Response> {
    if model::OUTPUTS.contains(&output) {
        Ok(())
    } else {
        Err(argument_error("output", "Value must be one of: hls, dash, cmaf"))
    }
}

pub(super) async fn timeline(request: &Request, env: &Env, actor: &Actor, video_raw: &str) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let sheets = db
        .prepare(
            "SELECT count(*) AS total FROM platform_video_timelines
             WHERE project_id = ?1 AND video_id = ?2 AND name <> 'timeline.vtt'",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id)].iter())?
        .first::<CountRow>(None)
        .await?
        .unwrap_or(CountRow { total: 0 });
    if sheets.total == 0 {
        return http::error(
            404,
            "video_timelines_not_found",
            "Video timeline could not be found. The video may still be processing.",
        );
    }
    let cue = db
        .prepare(
            "SELECT path FROM platform_video_timelines
             WHERE project_id = ?1 AND video_id = ?2 AND name = 'timeline.vtt' LIMIT 1",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id)].iter())?
        .first::<TimelinePath>(None)
        .await?
        .map(|row| row.path);
    let path = cue.filter(|path| !path.is_empty()).unwrap_or_else(|| format!("{video_id}/timeline/timeline.vtt"));
    let Some(key) = storage::artifact_key(&actor.project, &path) else {
        return http::error(
            404,
            "video_timelines_not_found",
            "Video timeline could not be found. The video may still be processing.",
        );
    };
    let r2 = env.bucket("FILES")?;
    let Some(object) = r2.get(key).execute().await? else {
        return http::error(
            404,
            "video_timelines_not_found",
            "Video timeline could not be found. The video may still be processing.",
        );
    };
    let bytes = match object.body() {
        Some(body) => body.bytes().await?,
        None => {
            return http::error(
                404,
                "video_timelines_not_found",
                "Video timeline could not be found. The video may still be processing.",
            );
        }
    };
    let body = with_project_cues(&String::from_utf8_lossy(&bytes), &actor.project);
    storage::send_bytes(request, body.into_bytes(), "text/vtt", MANIFEST_CACHE)
}

fn with_project_cues(vtt: &str, project: &str) -> String {
    let mut output = String::with_capacity(vtt.len());
    for line in vtt.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let suffix = &line[trimmed.len()..];
        let cue = trimmed.trim_start();
        if (cue.starts_with("previews/") || cue.starts_with("sprites/") || cue.starts_with("/v1/videos/"))
            && !cue.contains('?')
        {
            output.push_str(trimmed);
            output.push_str("?project=");
            output.push_str(project);
            output.push_str(suffix);
        } else {
            output.push_str(line);
        }
    }
    output
}

pub(super) async fn thumbnail(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    thumbnail_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let thumbnail_id = uid!(thumbnail_raw, "thumbnailId");
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let Some(thumbnail) = db
        .prepare(
            "SELECT path, name FROM platform_video_timelines
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&thumbnail_id)].iter())?
        .first::<TimelineRow>(None)
        .await?
    else {
        return http::error(
            404,
            "video_thumbnail_not_found",
            "Video thumbnail with the requested ID could not be found.",
        );
    };
    if thumbnail.name == "timeline.vtt" || thumbnail.path.is_empty() {
        return http::error(
            404,
            "video_thumbnail_not_found",
            "Video thumbnail with the requested ID could not be found.",
        );
    }
    let url = request.url()?;
    let mut width = 0i64;
    let mut height = 0i64;
    let mut output = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "width" => match value.parse::<i64>() {
                Ok(value) if (0..=4_000).contains(&value) => width = value,
                _ => return crate::account::invalid_parameter("width", "Value must be between 0 and 4000"),
            },
            "height" => match value.parse::<i64>() {
                Ok(value) if (0..=4_000).contains(&value) => height = value,
                _ => return crate::account::invalid_parameter("height", "Value must be between 0 and 4000"),
            },
            "output" if !value.is_empty() => output = Some(value.into_owned()),
            _ => (),
        }
    }
    let requested = match output.as_deref() {
        Some(output) => match storage::image_type(output) {
            Some(kind) => Some(kind),
            None => {
                return crate::account::invalid_parameter(
                    "output",
                    "Value must be one of: jpg, jpeg, png, gif, webp, heic, avif",
                );
            }
        },
        None => None,
    };
    if width > 0 || height > 0 {
        return http::error(
            501,
            "general_service_unsupported",
            "Thumbnail resizing has not been ported. The imported thumbnail can be served as stored.",
        );
    }
    let stored = storage::image_content_type(&thumbnail.path);
    if requested.is_some_and(|requested| requested != stored) {
        return http::error(
            501,
            "general_service_unsupported",
            "Thumbnail format conversion has not been ported. Omit `output` or request the stored format.",
        );
    }
    let Some(key) = storage::artifact_key(&actor.project, &thumbnail.path) else {
        return http::error(
            404,
            "video_thumbnail_not_found",
            "Video thumbnail with the requested ID could not be found.",
        );
    };
    let Some(mut response) = storage::send_artifact(request, env, &key, stored, THUMBNAIL_CACHE).await? else {
        return http::error(
            404,
            "video_thumbnail_not_found",
            "Video thumbnail with the requested ID could not be found.",
        );
    };
    let headers = response.headers_mut();
    headers.set("Vary", "Accept")?;
    let expires = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
        worker::Date::now().as_millis() as i64 + 30 * 24 * 60 * 60 * 1_000,
    )
    .map(|date| date.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
    .unwrap_or_default();
    headers.set("Expires", &expires)?;
    Ok(response)
}

pub(super) async fn master(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    output: &str,
    extension: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    if let Err(response) = valid_output(output) {
        return Ok(response);
    }
    let valid = (output == "hls" && extension == "m3u8")
        || (output == "dash" && extension == "mpd")
        || (output == "cmaf" && matches!(extension, "m3u8" | "mpd"));
    if !valid {
        return http::route_not_found();
    }
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let key = format!("{video_id}/outputs/{output}/master.{extension}");
    let content_type = if extension == "m3u8" { "application/x-mpegurl" } else { "application/dash+xml" };
    if let Some(key) = storage::artifact_key(&actor.project, &key)
        && let Some(response) = storage::send_artifact(request, env, &key, content_type, MANIFEST_CACHE).await?
    {
        return Ok(response);
    }
    let body = if extension == "m3u8" {
        hls_master(&db, actor, &video_id, output).await?
    } else {
        dash_master(&db, actor, &video_id, output).await?
    };
    let Some(body) = body else {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    };
    storage::send_bytes(request, body.into_bytes(), content_type, MANIFEST_CACHE)
}

async fn hls_master(db: &D1Database, actor: &Actor, video_id: &str, output: &str) -> Result<Option<String>> {
    let renditions = preferred_renditions(data::ready_renditions(db, &actor.project, video_id, output).await?);
    if renditions.is_empty() {
        return Ok(None);
    }
    let captions = ready_captions(db, &actor.project, video_id).await?;
    let base = format!("/v1/videos/{video_id}/outputs/{output}");
    let mut audios = Vec::new();
    let mut seen_audio = HashSet::new();
    for rendition in &renditions {
        let metadata: Value = serde_json::from_str(&rendition.metadata)?;
        for stream in metadata["hls"].as_array().into_iter().flatten() {
            if stream["type"].as_str() != Some("audio") {
                continue;
            }
            let language = stream["language"].as_str().filter(|value| !value.is_empty());
            let track = stream["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| stream["id"].as_i64().map(|value| value.to_string()))
                .unwrap_or_default();
            let key =
                if track.is_empty() { format!("lang:{}", language.unwrap_or_default()) } else { format!("id:{track}") };
            if !seen_audio.insert(key) {
                continue;
            }
            let name = stream["name"].as_str().filter(|value| !value.is_empty()).or(language);
            let uri = format!("{base}/renditions/{}/streams/{}/playlist.m3u8", rendition.id, track_or_zero(&track));
            audios.push((name.map(strip), language.map(strip), track, uri));
        }
    }
    distinct_audio_names(&mut audios);
    let has_audio = !audios.is_empty();
    let mut lines = vec!["#EXTM3U".to_owned(), "#EXT-X-VERSION:4".to_owned()];
    for (name, language, _track, uri) in &audios {
        let mut line = String::from("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"group_audio\"");
        if let Some(name) = name {
            line.push_str(&format!(",NAME=\"{name}\""));
        }
        line.push_str(",AUTOSELECT=YES");
        if let Some(language) = language {
            line.push_str(&format!(",LANGUAGE=\"{language}\""));
        }
        line.push_str(&format!(",URI=\"{}\"", with_project(uri, &actor.project)));
        lines.push(line);
    }
    for caption in &captions {
        let name = strip(&model::text(caption, "name"));
        let code = strip(&model::text(caption, "code"));
        let default = if model::boolean(caption, "default") { "YES" } else { "NO" };
        let caption_output = if output == "cmaf" { "hls" } else { output };
        let uri =
            format!("/v1/videos/{video_id}/outputs/{caption_output}/captions/{}/manifest", model::text(caption, "$id"));
        lines.push(format!(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{name}\",DEFAULT={default},\
             AUTOSELECT=YES,FORCED=NO,LANGUAGE=\"{code}\",URI=\"{}\"",
            with_project(&uri, &actor.project)
        ));
    }
    for rendition in &renditions {
        let metadata: Value = serde_json::from_str(&rendition.metadata)?;
        let name = model::text(&serde_json::from_str(&rendition.response)?, "name");
        for stream in metadata["hls"].as_array().into_iter().flatten() {
            if stream["type"].as_str() == Some("audio") {
                continue;
            }
            let bandwidth = stream["bandwidth"].as_i64().unwrap_or(0);
            let resolution = stream["resolution"].as_str().filter(|value| !value.is_empty());
            let mut codecs = stream["codecs"].as_str().map(str::to_owned);
            if has_audio {
                codecs = Some(with_audio_codec(codecs.as_deref()));
            }
            let track = stream["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| stream["id"].as_i64().map(|value| value.to_string()))
                .unwrap_or_default();
            let uri = format!("{base}/renditions/{}/streams/{}/playlist.m3u8", rendition.id, track_or_zero(&track));
            let mut line = format!("#EXT-X-STREAM-INF:BANDWIDTH={bandwidth}");
            if let Some(resolution) = resolution {
                line.push_str(&format!(",RESOLUTION={resolution}"));
            }
            line.push_str(&format!(",NAME=\"{}\"", strip(&name)));
            if let Some(codecs) = codecs {
                line.push_str(&format!(",CODECS=\"{}\"", strip(&codecs)));
            }
            if !captions.is_empty() {
                line.push_str(",SUBTITLES=\"subs\"");
            }
            if has_audio {
                line.push_str(",AUDIO=\"group_audio\"");
            }
            lines.push(line);
            lines.push(with_project(&uri, &actor.project));
        }
    }
    Ok(Some(lines.join("\n") + "\n"))
}

fn track_or_zero(track: &str) -> &str {
    if track.is_empty() { "0" } else { track }
}

fn distinct_audio_names(audios: &mut [(Option<String>, Option<String>, String, String)]) {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for audio in audios.iter() {
        let label = audio.0.clone().unwrap_or_default();
        *counts.entry(label).or_default() += 1;
    }
    for (index, audio) in audios.iter_mut().enumerate() {
        let label = audio.0.clone().unwrap_or_default();
        let track = if audio.2.is_empty() { index.to_string() } else { audio.2.clone() };
        if label.is_empty() {
            audio.0 = Some(format!("Audio {track}"));
        } else if counts.get(&label).copied().unwrap_or(0) > 1 {
            audio.0 = Some(format!("{label} {track}"));
        }
    }
}

fn with_audio_codec(codecs: Option<&str>) -> String {
    let audio = "mp4a.40.2";
    match codecs {
        None | Some("") => audio.to_owned(),
        Some(codecs) => {
            if codecs.split(',').any(|codec| codec.trim().starts_with("mp4a")) {
                codecs.to_owned()
            } else {
                format!("{codecs},{audio}")
            }
        }
    }
}

fn preferred_renditions(renditions: Vec<data::PlaybackRendition>) -> Vec<data::PlaybackRendition> {
    if renditions.iter().any(|rendition| model::codec(&rendition.codec).is_some_and(|codec| codec.id == "h264")) {
        return renditions
            .into_iter()
            .filter(|rendition| model::codec(&rendition.codec).is_some_and(|codec| codec.id == "h264"))
            .collect();
    }
    let Some(first) = renditions.first().map(|rendition| model::codec(&rendition.codec).map(|codec| codec.id)) else {
        return Vec::new();
    };
    renditions.into_iter().filter(|rendition| model::codec(&rendition.codec).map(|codec| codec.id) == first).collect()
}

async fn ready_captions(db: &D1Database, project: &str, video_id: &str) -> Result<Vec<Value>> {
    let rows = db
        .prepare(
            "SELECT response FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND status = 'ready'
             ORDER BY sequence ASC LIMIT 5000",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(video_id)].iter())?
        .all()
        .await?;
    #[derive(Deserialize)]
    struct Row {
        response: String,
    }
    rows.results::<Row>()?.into_iter().map(|row| Ok(serde_json::from_str(&row.response)?)).collect()
}

async fn dash_master(db: &D1Database, actor: &Actor, video_id: &str, output: &str) -> Result<Option<String>> {
    let renditions = preferred_renditions(data::ready_renditions(db, &actor.project, video_id, output).await?);
    let captions = ready_captions(db, &actor.project, video_id).await?;
    let base = format!("/v1/videos/{video_id}/outputs/{output}");
    let mut presentation: Value = json!({});
    let mut entries = String::new();
    let mut count = 0;
    for rendition in &renditions {
        let metadata: Value = serde_json::from_str(&rendition.metadata)?;
        let Some(mpd) = metadata.get("mpd").filter(|value| value.is_object()) else { continue };
        presentation = mpd["attributes"].clone();
        for adaptation in mpd["adaptations"].as_array().into_iter().flatten() {
            let stream = adaptation["id"].as_i64().unwrap_or(0);
            let segments =
                data::segments(db, &actor.project, SegmentOwner::Rendition, &rendition.id, Some(stream)).await?;
            if segments.is_empty() {
                continue;
            }
            let mut init = String::new();
            let mut media = Vec::new();
            for segment in &segments {
                let id = model::text(segment, "$id");
                let uri = with_project(&format!("{base}/renditions/{}/segments/{id}", rendition.id), &actor.project);
                if model::integer(segment, "isInit") == 1 {
                    init = uri;
                } else {
                    media.push(uri);
                }
            }
            let representation = &adaptation["representation"];
            let attributes = &representation["attributes"];
            let id = format!("{stream}-{}", rendition.id);
            let bandwidth = attributes["bandwidth"].as_i64().unwrap_or(0);
            let codecs = xml_escape(attributes["codecs"].as_str().unwrap_or_default());
            let width = attributes["width"].as_i64().unwrap_or(0);
            let height = attributes["height"].as_i64().unwrap_or(0);
            let mime = xml_escape(attributes["mimeType"].as_str().unwrap_or_default());
            entries.push_str(&format!(
                "<AdaptationSet id=\"{stream}\" contentType=\"{}\"><Representation id=\"{}\" \
                 bandwidth=\"{bandwidth}\" width=\"{width}\" height=\"{height}\" codecs=\"{codecs}\" mimeType=\"{mime}\">\
                 <BaseURL>{base}/renditions/{}/segments/</BaseURL><SegmentList>\
                 <Initialization sourceURL=\"{init}\"/>",
                xml_escape(adaptation["attributes"]["contentType"].as_str().unwrap_or("video")),
                xml_escape(&id),
                rendition.id,
            ));
            for uri in media {
                entries.push_str(&format!("<SegmentURL media=\"{uri}\"/>"));
            }
            entries.push_str("</SegmentList></Representation></AdaptationSet>");
            count += 1;
        }
    }
    if count == 0 {
        return Ok(None);
    }
    let mut captions_xml = String::new();
    for caption in &captions {
        let id = model::text(caption, "$id");
        let code = xml_escape(&model::text(caption, "code"));
        captions_xml.push_str(&format!(
            "<AdaptationSet id=\"{id}\" lang=\"{code}\" mimeType=\"text/vtt\">\
             <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"subtitle\"/>\
             <Representation><BaseURL>{}</BaseURL></Representation></AdaptationSet>",
            xml_escape(&with_project(&format!("{base}/captions/{id}/manifest"), &actor.project))
        ));
    }
    let duration = xml_escape(presentation["mediaPresentationDuration"].as_str().unwrap_or_default());
    let profiles = xml_escape(presentation["profiles"].as_str().unwrap_or("urn:mpeg:dash:profile:isoff-live:2011"));
    Ok(Some(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" profiles=\"{profiles}\" type=\"static\" \
         mediaPresentationDuration=\"{duration}\"><Period id=\"0\" start=\"PT0.0S\">{entries}{captions_xml}</Period></MPD>"
    )))
}

pub(super) async fn stream_playlist(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    output: &str,
    rendition_raw: &str,
    stream_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let rendition_id = uid!(rendition_raw, "renditionId");
    if !matches!(output, "hls" | "cmaf") {
        return crate::account::invalid_parameter("output", "Value must be one of: hls, cmaf");
    }
    let stream = match stream_raw.parse::<i64>() {
        Ok(stream) if (0..=10).contains(&stream) => stream,
        _ => return crate::account::invalid_parameter("streamId", "Value must be between 0 and 10"),
    };
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let Some(rendition) = db
        .prepare(
            "SELECT target_duration, status, output FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&rendition_id)].iter())?
        .first::<PlaybackRendition>(None)
        .await?
    else {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    };
    if rendition.status != model::STATUS_READY || rendition.output != output {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    }
    let key = format!("{video_id}/outputs/{output}/renditions/{rendition_id}/streams/{stream}/playlist.m3u8");
    if let Some(key) = storage::artifact_key(&actor.project, &key)
        && let Some(response) =
            storage::send_artifact(request, env, &key, "application/x-mpegurl", MANIFEST_CACHE).await?
    {
        return Ok(response);
    }
    let segments = data::segments(&db, &actor.project, SegmentOwner::Rendition, &rendition_id, Some(stream)).await?;
    if segments.is_empty() {
        return http::error(
            404,
            "video_rendition_segment_not_found",
            "Video rendition segment with the requested ID could not be found.",
        );
    }
    let base = format!("/v1/videos/{video_id}/outputs/{output}/renditions/{rendition_id}/segments/");
    let mut map = None;
    let mut lines = Vec::new();
    for segment in &segments {
        let id = model::text(segment, "$id");
        if model::integer(segment, "isInit") == 1 {
            map = Some(with_project(&format!("{base}{id}"), &actor.project));
            continue;
        }
        lines.push(format!("#EXTINF:{},", model::text(segment, "duration")));
        lines.push(with_project(&format!("{base}{id}"), &actor.project));
    }
    let version = if map.is_some() { 7 } else { 4 };
    let mut playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:{version}\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n",
        target_duration(&rendition.target_duration)
    );
    if let Some(map) = map {
        playlist.push_str(&format!("#EXT-X-MAP:URI=\"{map}\"\n"));
    }
    for line in lines {
        playlist.push_str(&line);
        playlist.push('\n');
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    storage::send_bytes(request, playlist.into_bytes(), "application/x-mpegurl", MANIFEST_CACHE)
}

fn target_duration(value: &str) -> i64 {
    value.parse::<f64>().ok().map(|value| value.ceil() as i64).filter(|value| *value > 0).unwrap_or(1)
}

pub(super) async fn rendition_segment(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    output: &str,
    rendition_raw: &str,
    segment_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let rendition_id = uid!(rendition_raw, "renditionId");
    let segment_id = uid!(segment_raw, "segmentId");
    if let Err(response) = valid_output(output) {
        return Ok(response);
    }
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let rendition = db
        .prepare(
            "SELECT status, output FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&rendition_id)].iter())?
        .first::<RenditionStatus>(None)
        .await?;
    let Some(rendition) = rendition.filter(|row| row.status == model::STATUS_READY && row.output == output) else {
        return http::error(
            404,
            "video_rendition_not_found",
            "Video rendition with the requested ID could not be found.",
        );
    };
    let _ = rendition;
    let Some(segment) = db
        .prepare(
            "SELECT path, file_name FROM platform_video_rendition_segments
             WHERE project_id = ?1 AND rendition_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&rendition_id), D1Type::Text(&segment_id)].iter())?
        .first::<SegmentRow>(None)
        .await?
    else {
        return http::error(
            404,
            "video_rendition_segment_not_found",
            "Video rendition segment with the requested ID could not be found.",
        );
    };
    let path = storage::join_path(&segment.path, &segment.file_name);
    let Some(key) = storage::artifact_key(&actor.project, &path) else {
        return http::error(
            404,
            "video_rendition_segment_not_found",
            "Video rendition segment with the requested ID could not be found.",
        );
    };
    let content_type = if output == "hls" { "video/mp2t" } else { "video/iso.segment" };
    match storage::send_artifact(request, env, &key, content_type, SEGMENT_CACHE).await? {
        Some(response) => Ok(response),
        None => http::error(
            404,
            "video_rendition_segment_not_found",
            "Video rendition segment with the requested ID could not be found.",
        ),
    }
}

pub(super) async fn caption_manifest(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    output: &str,
    caption_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let caption_id = uid!(caption_raw, "captionId");
    if let Err(response) = valid_output(output) {
        return Ok(response);
    }
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let Some(caption) = db
        .prepare(
            "SELECT path, target_duration, status, updated_at, file_id, size
             FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&caption_id)].iter())?
        .first::<CaptionRow>(None)
        .await?
    else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };
    if output == "dash" || output == "cmaf" {
        if caption.status != model::STATUS_READY || caption.path.is_empty() {
            return http::error(
                404,
                "video_caption_not_found",
                "Video caption with the requested ID could not be found.",
            );
        }
        let Some(key) = storage::artifact_key(&actor.project, &caption.path) else {
            return http::error(
                404,
                "video_caption_not_found",
                "Video caption with the requested ID could not be found.",
            );
        };
        let r2 = env.bucket("FILES")?;
        let Some(object) = r2.get(key).execute().await? else {
            return http::error(
                404,
                "video_caption_not_found",
                "Video caption with the requested ID could not be found.",
            );
        };
        let Some(body) = object.body() else {
            return http::error(
                404,
                "video_caption_not_found",
                "Video caption with the requested ID could not be found.",
            );
        };
        return send_caption(request, body.bytes().await?, &caption, "text/vtt");
    }
    let key = format!("{video_id}/outputs/{output}/captions/{caption_id}/manifest");
    if let Some(key) = storage::artifact_key(&actor.project, &key)
        && let Some(response) =
            storage::send_artifact(request, env, &key, "application/x-mpegurl", MANIFEST_CACHE).await?
    {
        return Ok(response);
    }
    let segments = data::segments(&db, &actor.project, SegmentOwner::Caption, &caption_id, None).await?;
    if segments.is_empty() {
        return http::error(
            404,
            "video_caption_segment_not_found",
            "Video caption segment with the requested ID could not be found.",
        );
    }
    let base = format!("/v1/videos/{video_id}/outputs/{output}/captions/{caption_id}/segments/");
    let mut playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n",
        target_duration(&caption.target_duration)
    );
    for segment in &segments {
        playlist.push_str(&format!("#EXTINF:{},\n", model::text(segment, "duration")));
        playlist.push_str(&with_project(&format!("{base}{}", model::text(segment, "$id")), &actor.project));
        playlist.push('\n');
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    storage::send_bytes(request, playlist.into_bytes(), "application/x-mpegurl", MANIFEST_CACHE)
}

pub(super) async fn caption_segment(
    request: &Request,
    env: &Env,
    actor: &Actor,
    video_raw: &str,
    output: &str,
    caption_raw: &str,
    segment_raw: &str,
) -> Result<Response> {
    let video_id = uid!(video_raw, "videoId");
    let caption_id = uid!(caption_raw, "captionId");
    let segment_id = uid!(segment_raw, "segmentId");
    if let Err(response) = valid_output(output) {
        return Ok(response);
    }
    let db = env.d1("PLATFORM")?;
    if let Err(response) = data::video_or_not_found(&db, &actor.project, actor, &video_id).await? {
        return Ok(response);
    }
    let Some(caption) = db
        .prepare(
            "SELECT path, target_duration, status, updated_at, file_id, size
             FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&video_id), D1Type::Text(&caption_id)].iter())?
        .first::<CaptionRow>(None)
        .await?
    else {
        return http::error(404, "video_caption_not_found", "Video caption with the requested ID could not be found.");
    };
    let Some(segment) = db
        .prepare(
            "SELECT path, file_name FROM platform_video_caption_segments
             WHERE project_id = ?1 AND caption_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(&caption_id), D1Type::Text(&segment_id)].iter())?
        .first::<SegmentRow>(None)
        .await?
    else {
        return http::error(
            404,
            "video_caption_segment_not_found",
            "Video caption segment with the requested ID could not be found.",
        );
    };
    let path = storage::join_path(&segment.path, &segment.file_name);
    let Some(key) = storage::artifact_key(&actor.project, &path) else {
        return http::error(
            404,
            "video_caption_segment_not_found",
            "Video caption segment with the requested ID could not be found.",
        );
    };
    let r2 = env.bucket("FILES")?;
    let Some(object) = r2.get(key).execute().await? else {
        return http::error(
            404,
            "video_caption_segment_not_found",
            "Video caption segment with the requested ID could not be found.",
        );
    };
    let Some(body) = object.body() else {
        return http::error(
            404,
            "video_caption_segment_not_found",
            "Video caption segment with the requested ID could not be found.",
        );
    };
    send_caption(request, body.bytes().await?, &caption, "text/vtt")
}

fn send_caption(request: &Request, bytes: Vec<u8>, caption: &CaptionRow, content_type: &str) -> Result<Response> {
    let etag = format!(
        "\"{:x}\"",
        Sha1::digest(format!("{}\0{}\0{}", caption.updated_at, caption.file_id, caption.size).as_bytes())
    );
    if request.headers().get("if-none-match")?.as_deref() == Some(etag.as_str()) {
        let mut response = Response::empty()?.with_status(304);
        let headers = response.headers_mut();
        headers.set("Cache-Control", CAPTION_CACHE)?;
        headers.set("ETag", &etag)?;
        return Ok(response);
    }
    let mut response = storage::send_bytes(request, bytes, content_type, CAPTION_CACHE)?;
    response.headers_mut().set("ETag", &etag)?;
    Ok(response)
}

fn strip(value: &str) -> String {
    value.chars().filter(|character| !matches!(character, '"' | '\r' | '\n')).collect()
}

fn with_project(uri: &str, project: &str) -> String {
    format!("{uri}{}project={project}", if uri.contains('?') { '&' } else { '?' })
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}
