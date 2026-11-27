use chrono::DateTime;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use worker::{EncodeBody, Env, Headers, Method, Range, Request, Response, Result};

use super::{Asset, DomainDeployment, Served, cache_headers_for};
use crate::{http, site_paths};

const PREVIEW_BANNER: &[u8] = include_bytes!("preview_banner.html");

pub(super) async fn send(
    request: &Request,
    env: &Env,
    served: &Served,
    encoding: Option<&str>,
    site: &DomainDeployment,
    set: &str,
    branded: bool,
) -> Result<Response> {
    let original = &served.asset;
    // A preview banner is appended as plain bytes, so the response switches to
    // the identity representation even when the client accepts a compressed one.
    let banner = branded && original.content_type.starts_with("text/html");
    let encoding = if banner { None } else { encoding };
    let asset = served.representation(encoding);
    let etag = match (banner, encoding) {
        (true, _) => format!("\"{}-{:x}\"", original.sha256, Sha256::digest(PREVIEW_BANNER)),
        (false, Some(coding)) => format!("\"{}-{coding}\"", asset.sha256),
        (false, None) => format!("\"{}\"", asset.sha256),
    };
    let changed = DateTime::from_timestamp(asset.modified_at, 0)
        .ok_or_else(|| worker::Error::RustError("invalid modification time in site asset manifest".into()))?
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let vary = served.vary();
    if let Some(status) = precondition(request.headers(), &etag, (!banner).then_some(asset.modified_at))? {
        let mut response = Response::empty()?.with_status(status);
        validators(&mut response, &etag, &changed, banner, encoding, vary, &original.path)?;
        return Ok(precompressed(response, encoding));
    }
    // Ranges address the stored document; an encoded variant is always sent
    // whole, exactly as the build shipped it.
    let range_header = request.headers().get("Range")?;
    let ranges = encoding.is_none() && !banner;
    let range = match range_header.as_deref().filter(|value| ranges && value.starts_with("bytes=")) {
        Some(value) if request.method() == Method::Get && allow_range(request.headers(), &etag, asset.modified_at)? => {
            match bytes_range(value, asset.size) {
                Some(bounds) => Some(bounds),
                None => {
                    let mut response = Response::empty()?.with_status(416);
                    response.headers_mut().set("Content-Range", &format!("bytes */{}", asset.size))?;
                    validators(&mut response, &etag, &changed, banner, None, vary, &original.path)?;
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
    let content_type =
        if original.content_type.is_empty() { "application/octet-stream" } else { &original.content_type };
    response.headers_mut().set("Content-Type", content_type)?;
    response.headers_mut().set("X-Content-Type-Options", "nosniff")?;
    let size = asset.size + if banner { PREVIEW_BANNER.len() as u64 } else { 0 };
    response.headers_mut().set("Content-Length", &range.map_or(size, |(start, end)| end - start + 1).to_string())?;
    validators(&mut response, &etag, &changed, banner, encoding, vary, &original.path)?;
    Ok(precompressed(response, encoding))
}

/// A `.br`/`.gz` sibling is already encoded. With the default `encodeBody:
/// "automatic"` the Workers runtime compresses a body again according to its
/// `Content-Encoding`, so the stored variant must leave as-is (`"manual"`).
fn precompressed(response: Response, encoding: Option<&str>) -> Response {
    if encoding.is_some() { response.with_encode_body(EncodeBody::Manual) } else { response }
}

/// The largest fallback document read into memory to be trimmed; a larger one
/// is streamed as stored.
const FALLBACK_LIMIT: u64 = 8 * 1024 * 1024;

/// A path without a file answered with the configured fallback document. The
/// reference static runtime (`openruntimes/static`, static-web-server
/// `--page-fallback`, hooks/server.sh) loads that page once with its
/// surrounding whitespace trimmed and answers it whole for every miss: a
/// fallback `index.html` ending with a newline is served without it.
pub(super) async fn send_fallback(
    request: &Request,
    env: &Env,
    served: &Served,
    site: &DomainDeployment,
    set: &str,
    branded: bool,
) -> Result<Response> {
    let asset = &served.asset;
    if asset.size > FALLBACK_LIMIT {
        return send(request, env, served, None, site, set, branded).await;
    }
    let key = site_paths::object_key(&site.project_id, &site.resource_id, &site.deployment_id, set, &asset.path);
    let Some(found) = env.bucket("SITES")?.get(key).execute().await?.filter(|object| object.size() == asset.size)
    else {
        return unavailable();
    };
    let Some(body) = found.body() else {
        return unavailable();
    };
    let mut page =
        String::from_utf8(body.bytes().await?).map(|text| text.trim().as_bytes().to_vec()).unwrap_or_default();
    if branded && asset.content_type.starts_with("text/html") {
        page.extend_from_slice(PREVIEW_BANNER);
    }
    let length = page.len();
    let mut response = if request.method() == Method::Head { Response::empty()? } else { Response::from_bytes(page)? };
    let content_type = if asset.content_type.is_empty() { "application/octet-stream" } else { &asset.content_type };
    response.headers_mut().set("Content-Type", content_type)?;
    response.headers_mut().set("X-Content-Type-Options", "nosniff")?;
    response.headers_mut().set("Content-Length", &length.to_string())?;
    cache_headers_for(&mut response, &asset.path)?;
    Ok(response)
}

fn branding(branded: bool, asset: &Asset, encoding: Option<&str>) -> bool {
    branded && encoding.is_none() && asset.content_type.starts_with("text/html")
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

fn validators(
    response: &mut Response,
    etag: &str,
    changed: &str,
    banner: bool,
    encoding: Option<&str>,
    vary: bool,
    path: &str,
) -> Result<()> {
    response.headers_mut().set("ETag", etag)?;
    if vary {
        response.headers_mut().set("Vary", "Accept-Encoding")?;
    }
    if let Some(encoding) = encoding {
        response.headers_mut().set("Content-Encoding", encoding)?;
    }
    if !banner {
        response.headers_mut().set("Last-Modified", changed)?;
        if encoding.is_none() {
            response.headers_mut().set("Accept-Ranges", "bytes")?;
        }
    }
    cache_headers_for(response, path)
}
