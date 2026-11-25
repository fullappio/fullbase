use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use worker::{Env, Range, Request, Response, Result};

use super::super::unsupported;
use super::compression;
use super::encryption;
use super::{FileRow, file_missing};
use crate::http;

const READ_BUFFER: u64 = 20_000_000;
const DOWNLOAD_WINDOW: u64 = 10 * 1024 * 1024;
const INLINE_MIMES: &str = include_str!("../../../../../../app/config/storage/mimes.php");

/// `rawurlencode()` leaves the unreserved characters of RFC 3986 untouched.
/// The reference builds `filename*` with it, so `.`, `-`, `_` and `~` must not
/// be percent-encoded.
const RAWURLENCODE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    name: String,
    mime_type: String,
    size_original: u64,
    #[serde(default)]
    compression: String,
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
    let compressed = !matches!(metadata.compression.as_str(), "" | compression::NONE);
    if compressed && metadata.compression != compression::GZIP {
        let message = format!("File compression `{}` has not been ported; use `none` or `gzip`.", metadata.compression);
        return unsupported(&message);
    }
    // The object's own metadata says whether it is encrypted, so a bucket
    // policy change never changes how an object stored before it is read.
    let Some(head) = r2.head(file.object_key.clone()).await? else {
        return file_missing();
    };
    let envelope = match encryption::Envelope::open(env, &head.custom_metadata()?).await {
        Ok(envelope) => envelope,
        Err(_) => return decryption_failed(),
    };
    let mut response = if compressed {
        // A compressed object is one gzip stream: the whole plaintext has to
        // exist before a byte range can address it. `sizeOriginal` and the
        // Range headers keep describing the plaintext, so a range slices the
        // decompressed bytes instead of the stored ones. The reference
        // compresses then encrypts, so the stored bytes are decrypted first.
        let Some(object) = r2.get(file.object_key.clone()).execute().await? else {
            return file_missing();
        };
        let Some(body) = object.body() else {
            return file_missing();
        };
        let mut stored = body.bytes().await?;
        if let Some(envelope) = &envelope {
            stored = match envelope.decrypt_all(&stored).await {
                Ok(bytes) => bytes,
                Err(_) => return decryption_failed(),
            };
        }
        let decoded = match compression::gunzip(&stored) {
            Ok(decoded) => decoded,
            Err(_) => return http::error(500, "general_server_error", "Failed to decompress the stored file."),
        };
        if decoded.len() as u64 != size {
            return http::error(
                500,
                "general_server_error",
                "The stored file does not decompress to its recorded size.",
            );
        }
        let body = match range {
            Some((start, end)) => match (usize::try_from(start), usize::try_from(end)) {
                (Ok(start), Ok(end)) => match decoded.get(start..=end) {
                    Some(body) => body,
                    None => {
                        return http::error(
                            500,
                            "general_server_error",
                            "The stored file is shorter than its recorded size.",
                        );
                    }
                },
                _ => return http::error(500, "general_server_error", "The stored file is too large to serve."),
            },
            None => decoded.as_slice(),
        };
        Response::from_bytes(body.to_vec())?
    } else if let Some(envelope) = &envelope {
        // Segmented objects are addressed by encrypted offset: only the
        // segments a range falls in are read, then the plaintext is sliced.
        // `sizeOriginal` and the Range headers describe the plaintext.
        match range {
            Some((start, end)) => {
                let first = start / encryption::SEGMENT;
                let last = end / encryption::SEGMENT;
                let length = encryption::offset(last - first + 1);
                let Some(object) = r2
                    .get(file.object_key.clone())
                    .range(Range::OffsetWithLength { offset: encryption::offset(first), length })
                    .execute()
                    .await?
                else {
                    return file_missing();
                };
                let Some(body) = object.body() else {
                    return file_missing();
                };
                let stored = body.bytes().await?;
                let plaintext = match envelope.decrypt(&stored, first, last == encryption::segments(size) - 1).await {
                    Ok(plaintext) => plaintext,
                    Err(_) => return decryption_failed(),
                };
                let Ok(from) = usize::try_from(start - first * encryption::SEGMENT) else {
                    return decryption_failed();
                };
                let Ok(to) = usize::try_from(end - start).map(|length| from + length + 1) else {
                    return decryption_failed();
                };
                let Some(body) = plaintext.get(from..to) else {
                    return decryption_failed();
                };
                Response::from_bytes(body.to_vec())?
            }
            None => {
                let Some(object) = r2.get(file.object_key.clone()).execute().await? else {
                    return file_missing();
                };
                let Some(body) = object.body() else {
                    return file_missing();
                };
                let stored = body.bytes().await?;
                let plaintext = match envelope.decrypt_all(&stored).await {
                    Ok(plaintext) => plaintext,
                    Err(_) => return decryption_failed(),
                };
                if plaintext.len() as u64 != size {
                    return http::error(
                        500,
                        "general_server_error",
                        "The stored file does not decrypt to its recorded size.",
                    );
                }
                Response::from_bytes(plaintext)?
            }
        }
    } else {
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
        let length = range.map_or(size, |(start, end)| end - start + 1);
        let window = if download { DOWNLOAD_WINDOW } else { READ_BUFFER };
        if length <= window {
            Response::from_bytes(body.bytes().await?)?
        } else {
            Response::from_stream(body.stream()?)?
        }
    };
    if let Some((start, end)) = range {
        response = response.with_status(206);
        response.headers_mut().set("Content-Range", &format!("bytes {start}-{end}/{size}"))?;
    }
    let allowed = INLINE_MIMES.lines().filter_map(|line| line.split('"').nth(1)).any(|kind| kind == metadata.mime_type);
    let mime = if download || allowed { metadata.mime_type.as_str() } else { "text/plain" };
    let disposition = if download || mime == "image/svg+xml" { "attachment" } else { "inline" };
    let (fallback, encoded) = disposition_filename(&metadata.name);
    let headers = response.headers_mut();
    headers.set("Content-Type", mime)?;
    headers
        .set("Content-Disposition", &format!("{disposition}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}"))?;
    headers.set("Cache-Control", "private, no-store")?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    headers
        .set("Content-Security-Policy", if download { "sandbox; script-src 'none';" } else { "script-src 'none';" })?;
    headers.set("Accept-Ranges", "bytes")?;
    headers.set("Content-Length", &range.map_or(size, |(start, end)| end - start + 1).to_string())?;
    Ok(response)
}

fn decryption_failed() -> Result<Response> {
    http::error(500, "general_server_error", "Failed to decrypt the stored file.")
}

/// The ASCII fallback and the encoded name exactly as
/// `Utopia\Response::setContentDisposition()` builds them. It walks bytes, so
/// a multi-byte UTF-8 character becomes one `_` for its leading byte and is
/// skipped for its continuation byte, while control characters, `"`, `\` and
/// `;` are dropped instead of replaced.
fn disposition_filename(name: &str) -> (String, String) {
    let mut fallback = String::with_capacity(name.len());
    for &byte in name.as_bytes() {
        if byte >= 0xC0 {
            fallback.push('_');
        } else if !(byte < 32 || byte >= 127 || matches!(byte, b'"' | b'\\' | b';')) {
            fallback.push(char::from(byte));
        }
    }
    if fallback.is_empty() {
        fallback.push_str("download");
    }
    let source = if name.is_empty() { "download" } else { name };
    (fallback, utf8_percent_encode(source, RAWURLENCODE).to_string())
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
