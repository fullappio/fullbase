use serde::Deserialize;
use serde_json::Value;
use worker::{
    Response, Result,
    d1::{D1Database, D1Type},
};

use crate::http;

use super::model::Actor;

#[derive(Deserialize)]
struct Row {
    response: String,
}

pub(super) async fn video(db: &D1Database, project: &str, actor: &Actor, id: &str) -> Result<Option<Value>> {
    let row = if actor.is_key() {
        db.prepare("SELECT response FROM platform_videos WHERE project_id = ?1 AND id = ?2")
            .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
            .first::<Row>(None)
            .await?
    } else {
        let roles = actor.roles_json()?;
        db.prepare(
            "SELECT response FROM platform_videos v
             WHERE v.project_id = ?1 AND v.id = ?2
               AND EXISTS (SELECT 1 FROM json_each(v.response, '$.\"$permissions\"') p
                           JOIN json_each(?3) r ON p.value = 'read(\"' || r.value || '\")')",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(id), D1Type::Text(&roles)].iter())?
        .first::<Row>(None)
        .await?
    };
    row.map(|row| Ok(serde_json::from_str(&row.response)?)).transpose()
}

pub(super) async fn video_or_not_found(
    db: &D1Database,
    project: &str,
    actor: &Actor,
    id: &str,
) -> Result<std::result::Result<Value, Response>> {
    Ok(match video(db, project, actor, id).await? {
        Some(video) => Ok(video),
        None => Err(http::error(404, "video_not_found", "Video with the requested ID could not be found.")?),
    })
}

pub(super) fn can_write(actor: &Actor, video: &Value) -> Result<std::result::Result<(), Response>> {
    if actor.is_key() || actor.permits(video, "update") {
        return Ok(Ok(()));
    }
    Ok(Err(http::error(
        401,
        "user_unauthorized",
        "The current user is not authorized to perform the requested action.",
    )?))
}

pub(super) fn can_delete(actor: &Actor, video: &Value) -> Result<std::result::Result<(), Response>> {
    if actor.is_key() || actor.permits(video, "delete") {
        return Ok(Ok(()));
    }
    Ok(Err(http::error(
        401,
        "user_unauthorized",
        "The current user is not authorized to perform the requested action.",
    )?))
}

pub(super) async fn rendition(db: &D1Database, project: &str, video_id: &str, id: &str) -> Result<Option<Value>> {
    let row = db
        .prepare(
            "SELECT response FROM platform_video_renditions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(video_id), D1Type::Text(id)].iter())?
        .first::<Row>(None)
        .await?;
    row.map(|row| Ok(serde_json::from_str(&row.response)?)).transpose()
}

pub(super) async fn caption(db: &D1Database, project: &str, video_id: &str, id: &str) -> Result<Option<Value>> {
    #[derive(Deserialize)]
    struct CaptionRow {
        response: String,
        file_id: String,
    }
    let row = db
        .prepare(
            "SELECT response, file_id FROM platform_video_captions
             WHERE project_id = ?1 AND video_id = ?2 AND id = ?3",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(video_id), D1Type::Text(id)].iter())?
        .first::<CaptionRow>(None)
        .await?;
    row.map(|row| {
        let mut document: Value = serde_json::from_str(&row.response)?;
        document["embedded"] = Value::Bool(row.file_id.is_empty());
        Ok(document)
    })
    .transpose()
}

#[derive(Clone, Copy)]
pub(super) enum SegmentOwner {
    Rendition,
    Caption,
}

impl SegmentOwner {
    fn table(self) -> &'static str {
        match self {
            Self::Rendition => "platform_video_rendition_segments",
            Self::Caption => "platform_video_caption_segments",
        }
    }

    fn column(self) -> &'static str {
        match self {
            Self::Rendition => "rendition_id",
            Self::Caption => "caption_id",
        }
    }
}

pub(super) async fn segments(
    db: &D1Database,
    project: &str,
    owner: SegmentOwner,
    owner_id: &str,
    stream: Option<i64>,
) -> Result<Vec<Value>> {
    let sql = match stream {
        Some(_) => format!(
            "SELECT response FROM {} WHERE project_id = ?1 AND {} = ?2 AND stream_id = ?3
             ORDER BY sequence ASC LIMIT 5000",
            owner.table(),
            owner.column()
        ),
        None => format!(
            "SELECT response FROM {} WHERE project_id = ?1 AND {} = ?2
             ORDER BY sequence ASC LIMIT 5000",
            owner.table(),
            owner.column()
        ),
    };
    let rows = match stream {
        Some(stream) => {
            db.prepare(sql)
                .bind_refs([D1Type::Text(project), D1Type::Text(owner_id), super::model::number(stream)].iter())?
                .all()
                .await?
        }
        None => db.prepare(sql).bind_refs([D1Type::Text(project), D1Type::Text(owner_id)].iter())?.all().await?,
    };
    rows.results::<Row>()?.into_iter().map(|row| Ok(serde_json::from_str(&row.response)?)).collect()
}

#[derive(Deserialize)]
pub(super) struct PlaybackRendition {
    pub id: String,
    pub response: String,
    pub metadata: String,
    pub codec: String,
}

pub(super) async fn ready_renditions(
    db: &D1Database,
    project: &str,
    video_id: &str,
    output: &str,
) -> Result<Vec<PlaybackRendition>> {
    db.prepare(
        "SELECT id, response, metadata, codec FROM platform_video_renditions
         WHERE project_id = ?1 AND video_id = ?2 AND output = ?3 AND status = 'ready'
         ORDER BY sequence ASC LIMIT 5000",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(video_id), D1Type::Text(output)].iter())?
    .all()
    .await?
    .results::<PlaybackRendition>()
}
