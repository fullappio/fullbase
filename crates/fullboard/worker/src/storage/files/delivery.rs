use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use worker::{Env, Range, Request, Response, Result};

use super::{FileRow, file_missing};
use crate::http;

const READ_BUFFER: u64 = 20_000_000;
const DOWNLOAD_WINDOW: u64 = 10 * 1024 * 1024;
const INLINE_MIMES: &str = include_str!("../../../../../../app/config/storage/mimes.php");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    name: String,
    mime_type: String,
    size_original: u64,
}

pub(super) async fn send(request: &Request, env: &Env, file: &FileRow, download: bool) -> Result<Response> {
    let metadata: Metadata = serde_json::from_str(&file.response)?;
    let size = metadata.size_original;
    let range = match request.headers().get("range")?.filter(|value| !value.is_empty()) {
        None => None,
        Some(header) => match parse_range(&header, size, download) {
            Some(range) => Some(range),
            None => {
                let mut response = http::error(
                    416,
                    "storage_invalid_range",
                    "The requested range is not satisfiable. Please check the value of the Range header.",
                )?;
                response.headers_mut().set("Content-Range", &format!("bytes */{size}"))?;
                return Ok(response);
            }
        },
    };
    let r2 = env.bucket("FILES")?;
    let mut get = r2.get(file.object_key.clone());
    if let Some((start, end)) = range {
        get = get.range(Range::OffsetWithLength { offset: start, length: end - start + 1 });
    }
    let Some(object) = get.execute().await? else {
        return file_missing();
    };
    let Some(body) = object.body() else {
        return file_missing();
    };
    let mut response = Response::from_stream(body.stream()?)?;
    if let Some((start, end)) = range {
        response = response.with_status(206);
        response.headers_mut().set("Content-Range", &format!("bytes {start}-{end}/{size}"))?;
    }
    let allowed = INLINE_MIMES.lines().filter_map(|line| line.split('"').nth(1)).any(|kind| kind == metadata.mime_type);
    let mime = if download || allowed { metadata.mime_type.as_str() } else { "text/plain" };
    let disposition = if download || mime == "image/svg+xml" { "attachment" } else { "inline" };
    let safe_name = metadata
        .name
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && !matches!(character, '\\' | '"') || character == ' ' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let encoded = utf8_percent_encode(&metadata.name, NON_ALPHANUMERIC);
    let headers = response.headers_mut();
    headers.set("Content-Type", mime)?;
    headers
        .set("Content-Disposition", &format!("{disposition}; filename=\"{safe_name}\"; filename*=UTF-8''{encoded}"))?;
    headers.set("Cache-Control", "private, no-store")?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    headers
        .set("Content-Security-Policy", if download { "sandbox; script-src 'none';" } else { "script-src 'none';" })?;
    headers.set("Accept-Ranges", "bytes")?;
    headers.set("Content-Length", &range.map_or(size, |(start, end)| end - start + 1).to_string())?;
    Ok(response)
}

fn parse_range(header: &str, size: u64, download: bool) -> Option<(u64, u64)> {
    if size == 0 || size > (1u64 << 53) - 1 {
        return None;
    }
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?.min(size);
        return (suffix != 0).then(|| (size - suffix, size - 1));
    }
    let start = start.parse::<u64>().ok()?;
    if start >= size {
        return None;
    }
    let max = if download { DOWNLOAD_WINDOW } else { READ_BUFFER };
    let end = if end.is_empty() {
        start + max - 1
    } else {
        let end = end.parse::<u64>().ok()?;
        if end < start {
            return None;
        }
        if end - start > READ_BUFFER { start + max - 1 } else { end }
    };
    Some((start, end.min(size - 1)))
}
