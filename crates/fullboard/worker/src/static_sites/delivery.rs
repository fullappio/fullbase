use chrono::DateTime;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use worker::{Env, Headers, Method, Range, Request, Response, Result};

use super::{Asset, DomainDeployment, cache_headers};
use crate::{http, site_paths};

const PREVIEW_BANNER: &[u8] = include_bytes!("preview_banner.html");

pub(super) async fn send(
    request: &Request,
    env: &Env,
    asset: &Asset,
    site: &DomainDeployment,
    set: &str,
    branded: bool,
) -> Result<Response> {
    let banner = branded && asset.content_type.starts_with("text/html");
    let etag = if banner {
        format!("\"{}-{:x}\"", asset.sha256, Sha256::digest(PREVIEW_BANNER))
    } else {
        format!("\"{}\"", asset.sha256)
    };
    let changed = DateTime::from_timestamp(asset.modified_at, 0)
        .ok_or_else(|| worker::Error::RustError("invalid modification time in site asset manifest".into()))?
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    if let Some(status) = precondition(request.headers(), &etag, (!banner).then_some(asset.modified_at))? {
        let mut response = Response::empty()?.with_status(status);
        validators(&mut response, &etag, &changed, banner)?;
        return Ok(response);
    }
    let range_header = request.headers().get("Range")?;
    let range = match range_header.as_deref().filter(|value| !banner && value.starts_with("bytes=")) {
        Some(value) if request.method() == Method::Get && allow_range(request.headers(), &etag, asset.modified_at)? => {
            match bytes_range(value, asset.size) {
                Some(bounds) => Some(bounds),
                None => {
                    let mut response = Response::empty()?.with_status(416);
                    response.headers_mut().set("Content-Range", &format!("bytes */{}", asset.size))?;
                    validators(&mut response, &etag, &changed, banner)?;
                    return Ok(response);
                }
            }
        }
        _ => None,
    };
    let key = site_paths::object_key(&site.project_id, &site.resource_id, &site.deployment_id, set, &asset.path);
    let bucket = env.bucket("SITES")?;
    let mut response = if request.method() == Method::Head {
        if bucket.head(&key).await?.is_none_or(|object| object.size() != asset.size) {
            return unavailable();
        }
        Response::empty()?
    } else {
        let mut get = bucket.get(key);
        if let Some((start, end)) = range {
            get = get.range(Range::OffsetWithLength { offset: start, length: end - start + 1 });
        }
        let found = get.execute().await?;
        let Some(found) = found.filter(|object| object.size() == asset.size) else {
            return unavailable();
        };
        let Some(body) = found.body() else {
            return unavailable();
        };
        let stream = body.stream()?;
        if banner {
            Response::from_stream(stream.chain(stream::once(async { Ok(PREVIEW_BANNER.to_vec()) })))?
        } else {
            Response::from_stream(stream)?
        }
    };
    if let Some((start, end)) = range {
        response = response.with_status(206);
        response.headers_mut().set("Content-Range", &format!("bytes {start}-{end}/{}", asset.size))?;
    }
    response.headers_mut().set("Content-Type", &asset.content_type)?;
    response.headers_mut().set("X-Content-Type-Options", "nosniff")?;
    let size = asset.size + if banner { PREVIEW_BANNER.len() as u64 } else { 0 };
    response.headers_mut().set("Content-Length", &range.map_or(size, |(start, end)| end - start + 1).to_string())?;
    validators(&mut response, &etag, &changed, banner)?;
    Ok(response)
}

fn unavailable() -> Result<Response> {
    http::error(503, "general_service_unavailable", "A file in the static deployment is unavailable.")
}

fn allow_range(headers: &Headers, etag: &str, modified: i64) -> Result<bool> {
    Ok(headers
        .get("If-Range")?
        .is_none_or(|value| value.trim() == etag || parse_date(&value).is_some_and(|requested| requested >= modified)))
}

fn precondition(headers: &Headers, etag: &str, modified: Option<i64>) -> Result<Option<u16>> {
    if let Some(value) = headers.get("If-Match")? {
        if !matches_tag(&value, etag, false) {
            return Ok(Some(412));
        }
    } else if let Some(modified) = modified
        && headers.get("If-Unmodified-Since")?.as_deref().and_then(parse_date).is_some_and(|date| modified > date)
    {
        return Ok(Some(412));
    }
    if let Some(value) = headers.get("If-None-Match")? {
        return Ok(matches_tag(&value, etag, true).then_some(304));
    }
    let requested = headers.get("If-Modified-Since")?.as_deref().and_then(parse_date);
    Ok(modified.zip(requested).is_some_and(|(modified, requested)| modified <= requested).then_some(304))
}

fn parse_date(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc2822(value).ok().map(|date| date.timestamp())
}

fn matches_tag(value: &str, etag: &str, weak: bool) -> bool {
    value.trim() == "*"
        || value.split(',').map(str::trim).any(|tag| tag == etag || (weak && tag.strip_prefix("W/") == Some(etag)))
}

fn bytes_range(value: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 || value.contains(',') {
        return None;
    }
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count = end.parse::<u64>().ok()?.min(size);
        return (count > 0).then_some((size - count, size - 1));
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() { size - 1 } else { end.parse::<u64>().ok()?.min(size - 1) };
    (start <= end).then_some((start, end))
}

fn validators(response: &mut Response, etag: &str, changed: &str, banner: bool) -> Result<()> {
    response.headers_mut().set("ETag", etag)?;
    if !banner {
        response.headers_mut().set("Last-Modified", changed)?;
        response.headers_mut().set("Accept-Ranges", "bytes")?;
    }
    cache_headers(response)
}
