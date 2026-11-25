use std::{collections::HashMap, ops::RangeInclusive, str::FromStr};

use serde::Deserialize;
use utopia_image::{Canvas, Error as ImageError, Gravity, Limits, OutputFormat, Transform};
use worker::{Env, Request, Response, Result};

use super::super::unsupported;
use super::compression;
use super::encryption;
use super::{FileRow, file_missing, invalid_parameter};
use crate::http;

const STORAGE: &str = include_str!("../../../../../../app/config/storage/inputs.php");
const LOGOS: &str = include_str!("../../../../../../app/config/storage/logos.php");
const OTHER_FILE: &[u8] = include_bytes!("../../../../../../app/config/storage/logos/none.png");
const LARGE_IMAGE: &[u8] = include_bytes!("../../../../../../app/config/storage/logos/image.png");
const VIDEO_FILE: &[u8] = include_bytes!("../../../../../../app/config/storage/logos/video.png");
const PREVIEW_LIMIT: u64 = 20_000_000;
/// Decoded pixel budget. The reference allows 576 MiB (50,000 x 50,000), but
/// a Worker isolate has 128 MiB total, so the port keeps a bounded budget:
/// 64 MiB covers the reference's 4,000 x 4,000 limit for RGBA input and a
/// 2,500 x 2,500 RGB PNG (the decode holds the file layout plus an RGBA copy).
const PIXEL_BUDGET: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceFile {
    name: String,
    mime_type: String,
    size_original: u64,
    size_actual: u64,
    #[serde(default)]
    compression: String,
}

struct Options {
    transform: Transform,
    output: Option<OutputFormat>,
    quality: Option<u8>,
    negotiate: bool,
    auto_gravity: bool,
}

impl Options {
    fn from_query(query: &HashMap<String, String>) -> std::result::Result<Self, &'static str> {
        let output = query.get("output").map_or("", String::as_str).to_ascii_lowercase();
        let negotiate = output == "auto";
        let output = if output.is_empty() || negotiate { None } else { Some(output.parse().map_err(|_| "output")?) };
        let gravity = query.get("gravity").map_or("center", String::as_str);
        let auto_gravity = gravity == "auto";
        let gravity = if auto_gravity { Gravity::Center } else { Gravity::from_name(gravity).ok_or("gravity")? };
        let quality = number(query, "quality", -1, -1..=100)?;
        let border_width = number(query, "borderWidth", 0, 0..=100)?;
        let border_color = color(query, "borderColor")?;
        let rotation = number(query, "rotation", 0i64, -360..=360)?.rem_euclid(360);
        let transform = Transform {
            width: number(query, "width", 0, 0..=4000)?,
            height: number(query, "height", 0, 0..=4000)?,
            gravity,
            opacity: number(query, "opacity", 1.0, 0.0..=1.0)?,
            background: color(query, "background")?,
            border: (border_width != 0).then(|| (border_width, border_color.unwrap_or_else(|| "#".to_owned()))),
            radius: number(query, "borderRadius", 0, 0..=4000)?,
            rotation,
            ..Transform::default()
        };
        Ok(Self { transform, output, quality: u8::try_from(quality).ok(), negotiate, auto_gravity })
    }
}

pub(super) async fn send(request: &Request, env: &Env, file: &FileRow) -> Result<Response> {
    let metadata: SourceFile = serde_json::from_str(&file.response)?;
    let query = request.url()?.query_pairs().into_owned().collect();
    let mut options = match Options::from_query(&query) {
        Ok(options) => options,
        Err(field) => return invalid_parameter(field),
    };
    let image = STORAGE.lines().any(|line| line.split('"').nth(3) == Some(metadata.mime_type.as_str()));
    let limit = setting(env, "_APP_STORAGE_PREVIEW_LIMIT", PREVIEW_LIMIT).min(PREVIEW_LIMIT);
    let limits = Limits {
        width: setting(env, "_APP_IMAGES_LIMIT_WIDTH", 50_000),
        height: setting(env, "_APP_IMAGES_LIMIT_HEIGHT", 50_000),
        memory: setting(env, "_APP_IMAGES_LIMIT_MEMORY", PIXEL_BUDGET).min(PIXEL_BUDGET),
    };
    let (canvas, original_format) = if image && metadata.size_original <= limit {
        let compressed = !matches!(metadata.compression.as_str(), "" | compression::NONE);
        if compressed && metadata.compression != compression::GZIP {
            let message =
                format!("File compression `{}` has not been ported; use `none` or `gzip`.", metadata.compression);
            return unsupported(&message);
        }
        let bucket = env.bucket("FILES")?;
        let Some(object) = bucket.get(file.object_key.clone()).execute().await? else {
            return file_missing();
        };
        // The reference decrypts before decompressing; the object's own
        // metadata says whether that step applies.
        let envelope = match encryption::Envelope::open(env, &object.custom_metadata()?).await {
            Ok(envelope) => envelope,
            Err(_) => {
                return http::error(500, "general_server_error", "Failed to decrypt the stored file.");
            }
        };
        let stored = if compressed || envelope.is_some() { metadata.size_actual } else { metadata.size_original };
        if object.size() != stored {
            return file_missing();
        }
        let Some(body) = object.body() else { return file_missing() };
        let mut bytes = body.bytes().await?;
        if let Some(envelope) = &envelope {
            bytes = match envelope.decrypt_all(&bytes).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return http::error(500, "general_server_error", "Failed to decrypt the stored file.");
                }
            };
            if !compressed && bytes.len() as u64 != metadata.size_original {
                return http::error(
                    500,
                    "general_server_error",
                    "The stored file does not decrypt to its recorded size.",
                );
            }
        }
        if compressed {
            bytes = match compression::gunzip(&bytes) {
                Ok(decoded) => decoded,
                Err(_) => return http::error(500, "general_server_error", "Failed to decompress the stored file."),
            };
            if bytes.len() as u64 != metadata.size_original {
                return http::error(
                    500,
                    "general_server_error",
                    "The stored file does not decompress to its recorded size.",
                );
            }
        }
        let canvas = match Canvas::decode(&bytes, limits) {
            Ok(canvas) => canvas,
            Err(error) => {
                let dimensions =
                    if error == ImageError::LimitExceeded { Canvas::source_dimensions(&bytes).ok() } else { None };
                return image_error(error, dimensions);
            }
        };
        (canvas, original_format(&metadata, file.preview_name.as_deref()))
    } else {
        let logo = if image { LARGE_IMAGE } else { logo_for(&metadata.mime_type) };
        options.transform.background.get_or_insert_with(|| "#eceff1".to_owned());
        match Canvas::decode(logo, limits) {
            Ok(canvas) => (canvas, OutputFormat::Png),
            Err(error) => return image_error(error, Canvas::source_dimensions(logo).ok()),
        }
    };
    if options.auto_gravity {
        return http::error(
            400,
            "general_argument_invalid",
            "Autogravity needs to be configured with _APP_AUTOGRAVITY_HOST to use automatic gravity",
        );
    }
    let output = if options.negotiate {
        let accept = request.headers().get("accept")?.unwrap_or_default();
        negotiated_output(&accept).unwrap_or(original_format)
    } else {
        options.output.unwrap_or(original_format)
    };
    let data = match canvas.apply(options.transform).and_then(|canvas| canvas.encode(output, options.quality)) {
        Ok(data) => data,
        Err(error) => return image_error(error, Some((canvas.width(), canvas.height()))),
    };
    let mut response = Response::from_bytes(data)?;
    let headers = response.headers_mut();
    headers.set("Content-Type", media_type(output))?;
    // The reference caches previews for 30 days (`Cache-Control` from
    // `cacheControlForStorage`). The Worker serves them from R2 each time, but
    // the client-visible contract keeps the same private max-age.
    headers.set("Cache-Control", "private, max-age=2592000")?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    if options.negotiate {
        headers.set("Vary", "Accept")?;
    }
    Ok(response)
}

pub(super) fn disabled() -> Result<Response> {
    http::error(
        403,
        "storage_bucket_transformations_disabled",
        "Image transformations are disabled for the requested bucket.",
    )
}

fn image_error(error: ImageError, dimensions: Option<(u32, u32)>) -> Result<Response> {
    match error {
        ImageError::LimitExceeded => {
            let message = match dimensions {
                Some((width, height)) => {
                    format!("Image resolution {width}x{height} exceeds the maximum allowed for processing")
                }
                None => "The image resolution exceeds the maximum allowed for processing.".to_owned(),
            };
            http::error(400, "storage_image_resolution_exceeded", &message)
        }
        ImageError::InvalidArgument(_) => http::error(400, "general_argument_invalid", &error.to_string()),
        _ => http::error(400, "storage_file_type_unsupported", &error.to_string()),
    }
}

fn number<T: FromStr + PartialOrd>(
    query: &HashMap<String, String>,
    field: &'static str,
    default: T,
    allowed: RangeInclusive<T>,
) -> std::result::Result<T, &'static str> {
    match query.get(field) {
        None => Ok(default),
        Some(value) => value.parse().ok().filter(|value| allowed.contains(value)).ok_or(field),
    }
}

fn color(query: &HashMap<String, String>, field: &'static str) -> std::result::Result<Option<String>, &'static str> {
    let Some(value) = query.get(field).filter(|value| !value.is_empty()) else { return Ok(None) };
    let value = value.strip_prefix('#').unwrap_or(value);
    if matches!(value.len(), 3 | 6) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(Some(format!("#{value}")))
    } else {
        Err(field)
    }
}

fn setting(env: &Env, key: &str, default: u64) -> u64 {
    env.var(key).ok().and_then(|value| value.to_string().parse().ok()).filter(|value| *value > 0).unwrap_or(default)
}

fn original_format(file: &SourceFile, preview_name: Option<&str>) -> OutputFormat {
    let name = preview_name.unwrap_or(&file.name);
    if let Some((_, suffix)) = name.rsplit_once('.').filter(|(_, suffix)| !suffix.is_empty()) {
        if matches!(suffix.to_ascii_lowercase().as_str(), "heic" | "heif") {
            // The Worker build has no HEVC encoder (`ravif` only), so it can
            // never answer `image/heic`. A decodable image with a .heic name
            // is served as JPEG instead of failing the whole preview.
            return OutputFormat::Jpeg;
        }
        return suffix.to_ascii_lowercase().parse().unwrap_or(OutputFormat::Jpeg);
    }
    match file.mime_type.as_str() {
        "image/png" => OutputFormat::Png,
        "image/gif" => OutputFormat::Gif,
        "image/webp" => OutputFormat::Webp,
        "image/heic" => OutputFormat::Jpeg,
        _ => OutputFormat::Jpeg,
    }
}

fn negotiated_output(accept: &str) -> Option<OutputFormat> {
    [OutputFormat::Avif, OutputFormat::Webp].into_iter().find(|candidate| {
        accept.split(',').any(|entry| {
            let mut segments = entry.split(';');
            let kind = segments.next().unwrap_or_default().trim();
            let quality = segments
                .filter_map(|parameter| parameter.split_once('='))
                .filter(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                .map(|(_, weight)| weight.trim().parse::<f64>().unwrap_or_default())
                .last()
                .unwrap_or(1.0);
            kind.eq_ignore_ascii_case(media_type(*candidate)) && quality > 0.0
        })
    })
}

fn media_type(output: OutputFormat) -> &'static str {
    match output {
        OutputFormat::Jpeg => "image/jpeg",
        OutputFormat::Png => "image/png",
        OutputFormat::Gif => "image/gif",
        OutputFormat::Webp => "image/webp",
        OutputFormat::Avif => "image/avif",
        OutputFormat::Heic => "image/heic",
    }
}

fn logo_for(mime: &str) -> &'static [u8] {
    if LOGOS.lines().any(|line| {
        line.trim_start().starts_with('\'')
            && line.contains("/logos/video.png")
            && line.split('\'').nth(1) == Some(mime)
    }) {
        VIDEO_FILE
    } else {
        OTHER_FILE
    }
}
