use futures_util::stream;
use serde::Deserialize;
use worker::{
    Bucket, Env, FixedLengthStream, Range, Request, Response, ResponseBody, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, resource_missing};
use crate::{account::invalid_parameter, compute_catalog::Kind, compute_runtime::deployment_missing, http};

const MAX_OPEN_RANGE: u64 = 10 * 1024 * 1024;

#[derive(Deserialize)]
struct Artifact {
    source_size: Option<u64>,
    complete: Option<u8>,
    deployment_sequence: Option<String>,
    parts: String,
}

#[derive(Deserialize)]
struct Part {
    size: u64,
    object_key: String,
}

struct Slice {
    part: Part,
    offset: u64,
    length: u64,
}

pub(super) async fn respond(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    id: &str,
    deployment: &str,
    scopes: &str,
) -> Result<Response> {
    let url = request.url()?;
    let artifact_type =
        url.query_pairs().filter(|(name, _)| name == "type").last().map(|(_, value)| value).unwrap_or("source".into());
    if !matches!(artifact_type.as_ref(), "source" | "output") {
        return invalid_parameter("type", "Value must be one of (source, output)");
    }
    let source = db
        .prepare(format!(
            "SELECT d.source_sequence AS deployment_sequence,u.source_size,(u.received=u.parts) AS complete,
                (SELECT json_group_array(json_object('object_key',object_key,'size',size)) FROM (
                    SELECT object_key,size FROM platform_compute_upload_parts
                    WHERE (project_id,deployment_id)=(d.project_id,d.id) ORDER BY number
                )) AS parts
         FROM platform_compute_resources r
         LEFT JOIN platform_compute_deployments d ON
            (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id)
                =(r.project_id,r.kind,r.id,r.source_sequence,?6)
         LEFT JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
         WHERE (r.project_id,r.kind,r.id)=(?1,?4,?5) AND {GRANTED}"
        ))
        .bind_refs([grant.project, grant.proof, scopes, kind.name(), id, deployment].map(D1Type::Text).iter())?
        .first::<Artifact>(None)
        .await?;
    let Some(source) = source else {
        return if grant.read(db).await?.is_some() { resource_missing(kind) } else { grant.denied(db).await };
    };
    if source.deployment_sequence.is_none() {
        return deployment_missing();
    }
    if artifact_type == "output" {
        return http::error(501, "general_service_unavailable", "Deployment output downloads require a build archive.");
    }
    let Some(size) = source.source_size.filter(|size| *size > 0 && source.complete == Some(1)) else {
        return deployment_missing();
    };
    let range = match request.headers().get("Range")?.filter(|range| !range.is_empty()) {
        None => None,
        Some(header) => match parse_range(&header, size) {
            Some(range) => Some(range),
            None => {
                return http::error(
                    416,
                    "storage_invalid_range",
                    "The requested range is not satisfiable. Please check the value of the Range header.",
                );
            }
        },
    };
    let (start, end) = range.unwrap_or((0, size - 1));
    let parts = serde_json::from_str::<Vec<Part>>(&source.parts)?;
    let Some(slices) = plan(parts, size, start, end) else {
        return deployment_missing();
    };

    let bucket = env.bucket("FILES")?;
    let body = stream::unfold((bucket, slices.into_iter()), |(bucket, mut slices)| async move {
        let slice = slices.next()?;
        let result = read_slice(&bucket, slice).await;
        Some((result, (bucket, slices)))
    });
    let body: worker::worker_sys::FixedLengthStream = FixedLengthStream::wrap(body, end - start + 1).into();
    let mut response = Response::from_body(ResponseBody::Stream(body.readable()))?;
    if range.is_some() {
        response = response.with_status(206);
        response.headers_mut().set("Accept-Ranges", "bytes")?;
        response.headers_mut().set("Content-Range", &format!("bytes {start}-{end}/{size}"))?;
    }
    let headers = response.headers_mut();
    headers.set("Content-Type", "application/gzip")?;
    headers.set("Cache-Control", "private, max-age=3888000")?;
    headers.set("Content-Length", &(end - start + 1).to_string())?;
    headers.set("Content-Disposition", &format!("attachment; filename=\"{deployment}-source.tar.gz\""))?;
    Ok(response)
}

fn parse_range(header: &str, size: u64) -> Option<(u64, u64)> {
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() { start.saturating_add(MAX_OPEN_RANGE - 1) } else { end.parse::<u64>().ok()? };
    let end = end.min(size - 1);
    (start <= end).then_some((start, end))
}

fn plan(parts: Vec<Part>, size: u64, start: u64, end: u64) -> Option<Vec<Slice>> {
    let mut plan = Vec::new();
    let mut offset = 0_u64;
    for part in parts {
        let next = offset.checked_add(part.size)?;
        let begin = start.max(offset);
        let limit = (end + 1).min(next);
        if begin < limit {
            plan.push(Slice { part, offset: begin - offset, length: limit - begin });
        }
        offset = next;
    }
    (offset == size && !plan.is_empty()).then_some(plan)
}

async fn read_slice(bucket: &Bucket, slice: Slice) -> Result<Vec<u8>> {
    let data = bucket
        .get(&slice.part.object_key)
        .range(Range::OffsetWithLength { offset: slice.offset, length: slice.length })
        .execute()
        .await?
        .filter(|object| object.size() == slice.part.size)
        .ok_or("Deployment archive part is unavailable.")?;
    let bytes = data.body().ok_or("Deployment archive part has no body.")?.bytes().await?;
    if bytes.len() as u64 != slice.length {
        return Err("Deployment archive part has an unexpected range length.".into());
    }
    Ok(bytes)
}
