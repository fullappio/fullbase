//! Pictures the avatars service draws or fetches: bundled artwork, initials,
//! QR codes, remote images and favicons, and screenshots.
//!
//! The reference `Avatar` action reads a bundled PNG and runs it through
//! `Utopia\Image\Canvas`; the same crate backs this file, so the rendered
//! pixels match for the same picture and size. The remaining providers either
//! draw with the bundled font and path data or re-encode a fetched image.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use utopia_image::{Canvas, Drawing, Error as ImageError, Limits, OutputFormat, Transform, has_glyph};
use worker::{
    Date, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Response, Result, Url, d1::D1Type,
    url::Host,
};

use super::{Fallible, Query, absolute_url, image_not_found, invalid, remote_url_failed, segment, unsupported};
use crate::{
    access::{self, Access, Denial, Scope},
    http,
    session::{self, SessionUser},
};

const FONT: &[u8] = include_bytes!("../../../../../app/assets/fonts/inter-v8-latin-regular.ttf");
const SURFACE: &str = "#4F4F4F";
const FIGURE: &str = "#FFFFFF";
pub(super) const USER_MARK: &str = "M7.5 6a4.5 4.5 0 1 1 9 0a4.5 4.5 0 0 1-9 0ZM3.751 20.105a8.25 8.25 0 0 1 16.498 0 .75.75 0 0 1-.437.695A18.683 18.683 0 0 1 12 22.5c-2.786 0-5.433-.608-7.812-1.7a.75.75 0 0 1-.437-.695Z";
pub(super) const TEAM_MARK: &str = "M8.25 6.75a3.75 3.75 0 1 1 7.5 0a3.75 3.75 0 0 1-7.5 0ZM15.75 9.75a3 3 0 1 1 6 0a3 3 0 0 1-6 0ZM2.25 9.75a3 3 0 1 1 6 0a3 3 0 0 1-6 0ZM6.31 15.117A6.745 6.745 0 0 1 12 12a6.745 6.745 0 0 1 6.709 7.498a.75 .75 0 0 1-.372 .568A12.696 12.696 0 0 1 12 21.75c-2.305 0-4.47-.612-6.337-1.684a.75 .75 0 0 1-.372-.568a6.787 6.787 0 0 1 1.019-4.38ZM5.082 14.254a8.287 8.287 0 0 0-1.308 5.135a9.687 9.687 0 0 1-1.764-.44l-.115-.04a.563 .563 0 0 1-.373-.487l-.01-.121a3.75 3.75 0 0 1 3.57-4.047ZM20.226 19.389a8.287 8.287 0 0 0-1.308-5.135a3.75 3.75 0 0 1 3.57 4.047l-.01 .121a.563 .563 0 0 1-.373 .486l-.115 .04c-.567 .2-1.156 .349-1.764 .441Z";

const CACHE_MONTH: &str = "private, max-age=2592000";
const CACHE_SIX_WEEKS: &str = "private, max-age=3888000";
/// The reference 501 message for a codec this build does not have.
const HEIC_OUTPUT: &str = "HEIC output is not available";
const FETCH_LIMIT: usize = 10 * 1024 * 1024;
/// Pixels one decoded avatar may hold; 8 MP is 32 MiB of RGBA.
const DECODE_PIXELS: u64 = 8_000_000;
const MAX_REDIRECTS: usize = 5;
const RATE_LIMIT: i64 = 60;
const RATE_WINDOW_MS: i64 = 60_000;
const SCREENSHOT_HEADER_LIMIT: usize = 512;
const SCREENSHOT_HEADERS: [&str; 2] = ["accept", "accept-language"];
const SCREENSHOT_PERMISSIONS: [&str; 20] = [
    "geolocation",
    "camera",
    "microphone",
    "notifications",
    "midi",
    "push",
    "clipboard-read",
    "clipboard-write",
    "payment-handler",
    "usb",
    "bluetooth",
    "accelerometer",
    "gyroscope",
    "magnetometer",
    "ambient-light-sensor",
    "background-sync",
    "persistent-storage",
    "screen-wake-lock",
    "web-share",
    "xr-spatial-tracking",
];
const SCREENSHOT_OUTPUTS: [(&str, &str); 7] = [
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
    ("heic", "image/heic"),
    ("avif", "image/avif"),
    ("gif", "image/gif"),
];

pub(super) enum Route<'a> {
    Browser(&'a str),
    CreditCard(&'a str),
    Flag(&'a str),
    Favicon,
    Image,
    Initials,
    Qr,
    Screenshot,
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let (head, tail) = path.split_once('/').unwrap_or((path, ""));
        match (method, head, tail) {
            (Method::Get, "browsers", code) if !code.is_empty() && !code.contains('/') => Some(Self::Browser(code)),
            (Method::Get, "credit-cards", code) if !code.is_empty() && !code.contains('/') => {
                Some(Self::CreditCard(code))
            }
            (Method::Get, "flags", code) if !code.is_empty() && !code.contains('/') => Some(Self::Flag(code)),
            (Method::Get, "favicon", "") => Some(Self::Favicon),
            (Method::Get, "image", "") => Some(Self::Image),
            (Method::Get, "initials", "") => Some(Self::Initials),
            (Method::Get, "qr", "") => Some(Self::Qr),
            (Method::Get, "screenshots", "") => Some(Self::Screenshot),
            _ => None,
        }
    }
}

pub(super) async fn respond(request: &mut Request, env: &Env, route: Route<'_>) -> Fallible {
    let session = match public_context(request, env).await? {
        Ok(session) => session,
        Err(response) => return Ok(response),
    };
    let remote = match route {
        Route::Image => Some("image"),
        Route::Favicon => Some("favicon"),
        Route::Screenshot => Some("screenshot"),
        _ => None,
    };
    if let Some(name) = remote
        && let Some(response) = throttle(request, env, name).await?
    {
        return Ok(response);
    }
    match route {
        Route::Browser(code) => artwork(request, &super::assets::BROWSERS, code),
        Route::CreditCard(code) => artwork(request, &super::assets::CREDIT_CARDS, code),
        Route::Flag(code) => artwork(request, &super::assets::FLAGS, code),
        Route::Initials => initials(request, session.as_ref()),
        Route::Image => image(request).await,
        Route::Favicon => favicon(request).await,
        Route::Qr => qr(request),
        Route::Screenshot => screenshot(request, env).await,
    }
}

/// Public access to generated avatars.
///
/// The reference scopes these routes `avatars.read`, which guests hold, so no
/// credential is required. The project must still exist and expose the service.
/// `mode=admin` is accepted here (the console opens project avatars that way);
/// its session is only used to resolve the initials fallback name.
#[derive(serde::Deserialize)]
struct Gate {
    rest_enabled: u8,
    services: String,
}

async fn public_context(request: &Request, env: &Env) -> Result<std::result::Result<Option<SessionUser>, Response>> {
    let project = access::request_project(request)?;
    if !access::admin_mode(request, &project)? {
        return Ok(match access::require_project(request, env, Scope::Public, &project).await? {
            Access::Granted { session, .. } => Ok(session),
            Access::Denied(denial) => Err(denial.response()?),
        });
    }
    // Admin mode is rejected by `access::require` (it exists for routes that
    // run on the project DB with a checked console session). Public avatars do
    // not need a project session, so only the project's own gates and the
    // console session are resolved here.
    let db = env.d1("PLATFORM")?;
    let row = db
        .prepare("SELECT rest_enabled, services FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<Gate>(None)
        .await?;
    let Some(Gate { rest_enabled, services }) = row else {
        return Ok(Err(Denial::ProjectNotFound.response()?));
    };
    if rest_enabled == 0 {
        return Ok(Err(Denial::ApiDisabled.response()?));
    }
    let services: Value = serde_json::from_str(&services)?;
    if services["avatars"] == false {
        return Ok(Err(Denial::ServiceDisabled.response()?));
    }
    Ok(Ok(session::resolve(request, &db, "console").await?))
}

/// A fixed-window quota for the routes that fetch and decode caller URLs.
///
/// `_APP_OPTIONS_ABUSE=disabled` turns it off, as it turns off the reference's
/// account abuse limits. The counter lives in the platform abuse table, keyed
/// by route and caller address, so one project cannot exhaust another's quota.
async fn throttle(request: &Request, env: &Env, route: &str) -> Result<Option<Response>> {
    // Only the edge-provided address is trusted. `x-forwarded-for` is
    // caller-controlled unless a proxy rewrites it, so it must never key a
    // quota; requests without the header share one bucket.
    let address = request
        .headers()
        .get("cf-connecting-ip")?
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "direct".to_owned());
    let project = access::request_project(request)?;
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let expiry = (now / RATE_WINDOW_MS + 1) * RATE_WINDOW_MS;
    let subject = format!("avatars-{route}:{:x}", Sha256::digest(address.as_bytes()));
    let attempts = db
        .prepare(
            "INSERT INTO platform_auth_attempts(project_id,subject,expires_at_ms,attempts)
             SELECT ?1,?2,?3,1
             WHERE NOT EXISTS (SELECT 1 FROM platform_auth_attempts
                               WHERE project_id=?1 AND subject=?2 AND expires_at_ms=?3 AND attempts>=?4)
             ON CONFLICT(project_id,subject,expires_at_ms) DO UPDATE SET attempts=attempts+1
             RETURNING attempts",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&subject),
            &D1Type::Real(expiry as f64),
            &D1Type::Integer(RATE_LIMIT as i32),
        ])?
        .first::<i64>(Some("attempts"))
        .await?;
    if attempts.is_some() {
        return Ok(None);
    }
    let mut response = http::error(
        429,
        "general_rate_limit_exceeded",
        "Rate limit for the current endpoint has been exceeded. Please try again after some time.",
    )?;
    let headers = response.headers_mut();
    headers.set("Retry-After", &((expiry - now + 999) / 1000).to_string())?;
    headers.set("X-RateLimit-Limit", &RATE_LIMIT.to_string())?;
    headers.set("X-RateLimit-Remaining", "0")?;
    headers.set("X-RateLimit-Reset", &(expiry / 1000).to_string())?;
    Ok(Some(response))
}

/// The bundled artwork sets all take the same parameters and answer with PNG.
///
/// `:code` is the route's `WhiteList` parameter: an unknown code is a
/// `general_argument_invalid` (400), not a missing avatar.
fn artwork(request: &Request, set: &[(&str, &[u8])], code: &str) -> Fallible {
    let code = segment(code).unwrap_or_default().to_lowercase();
    let Some((_, bytes)) = set.iter().find(|(key, _)| *key == code) else {
        return Ok(invalid("code"));
    };
    let query = Query::parse(request)?;
    let width = query.number("width", 100, 0..=2000)?;
    let height = query.number("height", 100, 0..=2000)?;
    let quality = query.number("quality", -1, -1..=100)?;

    let data = transform(bytes, width as u32, height as u32, OutputFormat::Png, quality_of(quality))
        .map_err(|_| worker::Error::RustError("bundled avatar could not be rendered".into()))?;
    Ok(picture(data, "image/png", CACHE_MONTH)?)
}

fn quality_of(quality: i64) -> Option<u8> {
    (quality >= 0).then_some(quality as u8)
}

/// Decodes, crops and re-encodes an image under the platform limits.
///
/// The reference allows 576 MiB of decoded pixels; a Worker isolate has 128 MiB
/// in total, so the pixel budget is capped below that. Dimension limits match
/// `_APP_IMAGES_LIMIT_WIDTH` / `_APP_IMAGES_LIMIT_HEIGHT`.
pub(super) fn transform(
    bytes: &[u8],
    width: u32,
    height: u32,
    output: OutputFormat,
    quality: Option<u8>,
) -> std::result::Result<Vec<u8>, ImageError> {
    // A public request may name any remote picture. Its header is read before
    // the pixels are decoded, so an image past the budget costs one header read
    // instead of a full decode. 8 MP is 32 MiB of RGBA, the same ceiling the
    // decoder below enforces.
    let (source_width, source_height) = Canvas::source_dimensions(bytes)?;
    if u64::from(source_width) * u64::from(source_height) > DECODE_PIXELS {
        return Err(ImageError::LimitExceeded);
    }
    let limits = Limits { width: 50_000, height: 50_000, memory: 32 * 1024 * 1024 };
    let canvas = Canvas::decode(bytes, limits)?;
    canvas.apply(Transform { width, height, ..Transform::default() })?.encode(output, quality)
}

/// The 501 a format this build cannot read or write deserves, carrying the
/// image library's own message (`HEIC input is not available`, `AVIF output is
/// not available`, …). `None` means the failure is a damaged, unsupported or
/// oversized picture, which the route reports with its usual 404.
///
/// HEIC needs libheif and an HEVC decoder, neither of which is a pure-Rust
/// dependency, so the Worker cannot silently pass a HEIC picture through as if
/// it had been rendered.
fn unavailable(error: &ImageError) -> Result<Option<Response>> {
    let ImageError::UnsupportedFormat(message) = error else { return Ok(None) };
    if !message.ends_with("input is not available") && !message.ends_with("output is not available") {
        return Ok(None);
    }
    Ok(Some(unsupported(message)?))
}

fn initials(request: &Request, session: Option<&SessionUser>) -> Fallible {
    let query = Query::parse(request)?;
    // `Text(128)` accepts an empty name; the reference then falls back to the
    // signed-in user's name or email.
    let name = query.text("name", 0, 128)?.filter(|name| !name.is_empty());
    let width = query.number("width", 500, 0..=2000)?;
    let height = query.number("height", 500, 0..=2000)?;
    let background = query.text("background", 1, 6)?.unwrap_or_default();
    if !background.is_empty()
        && (!matches!(background.len(), 3 | 6) || !background.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Ok(invalid("background"));
    }

    let name = match name {
        Some(name) => name.to_owned(),
        None => session.map(session_name).unwrap_or_default(),
    };
    let data = initials_png(&name, width as u32, height as u32, background)
        .map_err(|_| worker::Error::RustError("initials could not be rendered".into()))?;
    Ok(picture(data, "image/png", CACHE_SIX_WEEKS)?)
}

fn session_name(session: &SessionUser) -> String {
    serde_json::from_str::<Value>(&session.account_profile).ok().map_or_else(String::new, |profile| {
        profile["name"].as_str().filter(|name| !name.is_empty()).or(profile["email"].as_str()).unwrap_or("").to_owned()
    })
}

/// Draws the initials square the way `Appwrite\AvatarPhotos\Providers\Initials`
/// does: one to four letters, centred, on the neutral surface or the colour the
/// caller chose.
pub(super) fn initials_png(
    name: &str,
    width: u32,
    height: u32,
    background: &str,
) -> std::result::Result<Vec<u8>, ImageError> {
    let initials = initials_text(name);
    let width = if width > 0 { width } else { 500 };
    let height = if height > 0 { height } else { 500 };
    let background = if background.is_empty() { SURFACE.to_owned() } else { format!("#{background}") };
    let size = f64::from(width.min(height)) * 1.6 / (2.0 + initials.chars().count() as f64);
    let limits = Limits { width: 50_000, height: 50_000, memory: 32 * 1024 * 1024 };

    Canvas::blank(width, height, &background, limits)?
        .draw(Drawing::Text {
            text: initials,
            font: FONT.into(),
            size,
            color: FIGURE.to_owned(),
            x: f64::from(width) / 1.97,
            y: f64::from(height) / 2.0 + size / 3.0,
        })?
        .encode(OutputFormat::Png, None)
}

/// First letter of every word, uppercased, capped at four, mapped onto glyphs
/// the bundled Latin font has.
fn initials_text(name: &str) -> String {
    let upper = name.trim().trim_start_matches('@').to_uppercase();
    let mut words: Vec<&str> = upper.split(' ').collect();
    if words.len() == 1 {
        words = words[0].split('_').collect();
    }
    let words: Vec<&str> = words
        .into_iter()
        .filter(|word| word.chars().next().is_some_and(|first| first.is_alphabetic() || first.is_numeric()))
        .take(4)
        .collect();
    let mut letters = String::new();
    for word in words {
        if let Some(first) = word.chars().next() {
            letters.push(first);
        }
    }
    letters.chars().filter_map(drawable).collect()
}

fn drawable(character: char) -> Option<char> {
    if has_glyph(FONT, character).unwrap_or(false) {
        return Some(character);
    }
    let latin = latin(character)?;
    has_glyph(FONT, latin).unwrap_or(false).then_some(latin)
}

/// A small Any-Latin/Latin-ASCII approximation for the scripts the bundled
/// font cannot draw. Characters without an entry are dropped, which is what the
/// reference does when no transliteration is available.
fn latin(character: char) -> Option<char> {
    let mapped = match character {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => 'A',
        'Æ' | 'Ǽ' => 'A',
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => 'C',
        'Ď' | 'Đ' | 'Ð' => 'D',
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => 'G',
        'Ĥ' | 'Ħ' => 'H',
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => 'I',
        'Ĵ' => 'J',
        'Ķ' => 'K',
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => 'L',
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => 'N',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'Œ' => 'O',
        'Ŕ' | 'Ŗ' | 'Ř' => 'R',
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'ß' => 'S',
        'Ţ' | 'Ť' | 'Ŧ' | 'Þ' => 'T',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => 'U',
        'Ŵ' => 'W',
        'Ý' | 'Ŷ' | 'Ÿ' => 'Y',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        'А' => 'A',
        'Б' => 'B',
        'В' => 'V',
        'Г' => 'G',
        'Д' => 'D',
        'Е' | 'Ё' | 'Э' => 'E',
        'Ж' | 'З' => 'Z',
        'И' | 'Й' | 'Ы' => 'I',
        'К' | 'Х' => 'K',
        'Л' => 'L',
        'М' => 'M',
        'Н' => 'N',
        'О' => 'O',
        'П' => 'P',
        'Р' => 'R',
        'С' => 'S',
        'Т' | 'Ц' => 'T',
        'У' | 'Ю' => 'U',
        'Ф' => 'F',
        'Ч' => 'C',
        'Ш' | 'Щ' => 'S',
        'Ъ' | 'Ь' => return None,
        'Я' => 'A',
        'Α' => 'A',
        'Β' => 'B',
        'Γ' => 'G',
        'Δ' => 'D',
        'Ε' => 'E',
        'Ζ' => 'Z',
        'Η' | 'Ι' => 'I',
        'Θ' => 'T',
        'Κ' => 'K',
        'Λ' => 'L',
        'Μ' => 'M',
        'Ν' => 'N',
        'Ξ' => 'X',
        'Ο' | 'Ω' => 'O',
        'Π' => 'P',
        'Ρ' => 'R',
        'Σ' => 'S',
        'Τ' => 'T',
        'Υ' => 'Y',
        'Φ' => 'F',
        'Χ' => 'X',
        'Ψ' => 'P',
        _ => return None,
    };
    Some(mapped)
}

/// Draws the built-in placeholder: the Appwrite figure on the neutral surface.
pub(super) fn fallback_png(width: u32, height: u32, mark: &str) -> std::result::Result<Vec<u8>, ImageError> {
    let width = if width > 0 { width } else { 256 };
    let height = if height > 0 { height } else { 256 };
    let box_size = f64::from(width.min(height)) * 0.55;
    let limits = Limits { width: 50_000, height: 50_000, memory: 32 * 1024 * 1024 };
    Canvas::blank(width, height, SURFACE, limits)?
        .draw(Drawing::Path {
            data: mark.to_owned(),
            color: FIGURE.to_owned(),
            x: (f64::from(width) - box_size) / 2.0,
            y: (f64::from(height) - box_size) / 2.0,
            scale: box_size / 24.0,
        })?
        .encode(OutputFormat::Png, None)
}

async fn image(request: &Request) -> Fallible {
    let query = Query::parse(request)?;
    let url = query.required_text("url", 1, 2048)?;
    let width = query.number("width", 400, 0..=2000)?;
    let height = query.number("height", 400, 0..=2000)?;
    let Some(url) = public_url(url) else { return Ok(invalid("url")) };

    let Some(fetched) = fetch(&url, FETCH_LIMIT).await? else { return Ok(remote_url_failed()?) };
    if fetched.status != 200 {
        return Ok(image_not_found()?);
    }
    let data = match transform(&fetched.body, width as u32, height as u32, OutputFormat::Png, Some(80)) {
        Ok(data) => data,
        Err(error) => {
            if let Some(response) = unavailable(&error)? {
                return Ok(response);
            }
            return Ok(image_not_found()?);
        }
    };
    Ok(picture(data, "image/png", CACHE_MONTH)?)
}

async fn favicon(request: &Request) -> Fallible {
    let query = Query::parse(request)?;
    let url = query.required_text("url", 1, 2048)?;
    let Some(page) = public_url(url) else { return Ok(invalid("url")) };

    let Some(fetched) = fetch(&page, FETCH_LIMIT).await? else { return Ok(remote_url_failed()?) };
    let html = String::from_utf8_lossy(&fetched.body);
    let (icon_url, kind) = icon_candidate(&html, &fetched.url);
    let Some(icon) = fetch(&icon_url, FETCH_LIMIT).await? else { return Ok(remote_url_failed()?) };
    if icon.status != 200 {
        return Ok(http::error(404, "avatar_icon_not_found", "The requested favicon could not be found.")?);
    }
    if kind == "ico" {
        if icon.body.is_empty()
            || starts_with_ignoring_case(&icon.body, b"<html")
            || starts_with_ignoring_case(&icon.body, b"<!doc")
        {
            return Ok(http::error(404, "avatar_icon_not_found", "The requested favicon could not be found.")?);
        }
        return Ok(picture(icon.body, "image/x-icon", CACHE_MONTH)?);
    }
    if kind == "svg" {
        let Some(clean) = sanitize_svg(&icon.body) else {
            return Ok(http::error(400, "avatar_svg_sanitization_failed", "SVG sanitization failed.")?);
        };
        let mut response = picture(clean, "image/svg+xml", CACHE_MONTH)?;
        // A sanitizer regression must not turn a favicon into script on the
        // avatar origin: inline SVG is served under a sandboxing policy.
        response.headers_mut().set("Content-Security-Policy", "default-src 'none'; sandbox")?;
        return Ok(response);
    }
    match transform(&icon.body, 56, 56, OutputFormat::Png, Some(80)) {
        Ok(data) => Ok(picture(data, "image/png", CACHE_MONTH)?),
        Err(error) => {
            if let Some(response) = unavailable(&error)? {
                return Ok(response);
            }
            Ok(http::error(404, "avatar_icon_not_found", "The requested favicon could not be found.")?)
        }
    }
}

fn starts_with_ignoring_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Picks the icon `<link>` the reference would, and reports its kind.
fn icon_candidate(html: &str, page: &Url) -> (Url, String) {
    let mut best: Option<(Url, String, u64)> = None;
    for link in links(html) {
        let rel = link.rel.to_ascii_lowercase();
        if !matches!(rel.as_str(), "icon" | "shortcut icon") {
            continue;
        }
        let Ok(absolute) = page.join(&link.href) else { continue };
        if !matches!(absolute.scheme(), "http" | "https") {
            continue;
        }
        let Some(extension) = extension(&absolute) else { continue };
        match extension.as_str() {
            "svg" => best = Some((absolute, extension, u64::MAX)),
            "ico" | "png" | "jpg" | "jpeg" => {
                let sizes = link.sizes.to_ascii_lowercase();
                let mut parts = sizes.split('x');
                let width: u64 = parts.next().and_then(|value| value.trim().parse().ok()).unwrap_or(0);
                let height: u64 = parts.next().and_then(|value| value.trim().parse().ok()).unwrap_or(0);
                let space = width.saturating_mul(height);
                if best.as_ref().is_none_or(|(_, _, best_space)| space >= *best_space) {
                    best = Some((absolute, extension, space));
                }
            }
            _ => {}
        }
    }
    match best {
        Some((url, extension, _)) => (url, extension),
        None => {
            let fallback = page.join("/favicon.ico").unwrap_or_else(|_| page.clone());
            (fallback, "ico".to_owned())
        }
    }
}

fn extension(url: &Url) -> Option<String> {
    let name = url.path().rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

struct Link {
    rel: String,
    href: String,
    sizes: String,
}

/// Reads the `<link>` elements of an HTML page. The reference uses DOMDocument;
/// only the attributes favicon selection needs are read here.
fn links(html: &str) -> Vec<Link> {
    let mut links = Vec::new();
    let mut offset = 0;
    while let Some(start) = html[offset..].find('<').map(|found| offset + found) {
        let Some(end) = tag_end(html, start) else { break };
        let inner = &html[start + 1..end];
        offset = end + 1;
        if !inner.get(..4).is_some_and(|name| name.eq_ignore_ascii_case("link")) {
            continue;
        }
        if !inner.get(4..5).is_some_and(|next| next.chars().all(char::is_whitespace) || next == "/") {
            continue;
        }
        let mut rel = String::new();
        let mut href = String::new();
        let mut sizes = String::new();
        for (name, value) in attributes(inner.get(4..).unwrap_or_default()) {
            match name.to_ascii_lowercase().as_str() {
                "rel" => rel = value,
                "href" => href = value,
                "sizes" => sizes = value,
                _ => {}
            }
        }
        if !href.is_empty() {
            links.push(Link { rel, href, sizes });
        }
    }
    links
}

/// The index of the `>` closing the tag that starts at `start`, ignoring `>`
/// inside quoted attribute values.
fn tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut quoted: Option<u8> = None;
    for (offset, &byte) in bytes.iter().enumerate().skip(start + 1) {
        match quoted {
            Some(mark) if byte == mark => quoted = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quoted = Some(byte),
            None if byte == b'>' => return Some(offset),
            None => {}
        }
    }
    None
}

fn attributes(source: &str) -> Vec<(String, String)> {
    let bytes = source.as_bytes();
    let mut attributes = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        while offset < bytes.len() && (bytes[offset].is_ascii_whitespace() || bytes[offset] == b'/') {
            offset += 1;
        }
        let name_start = offset;
        while offset < bytes.len()
            && !bytes[offset].is_ascii_whitespace()
            && bytes[offset] != b'='
            && bytes[offset] != b'>'
        {
            offset += 1;
        }
        if name_start == offset {
            break;
        }
        let name = &source[name_start..offset];
        while offset < bytes.len() && bytes[offset].is_ascii_whitespace() {
            offset += 1;
        }
        let mut value = String::new();
        if bytes.get(offset) == Some(&b'=') {
            offset += 1;
            while offset < bytes.len() && bytes[offset].is_ascii_whitespace() {
                offset += 1;
            }
            if let Some(&quote) = bytes.get(offset).filter(|byte| **byte == b'"' || **byte == b'\'') {
                offset += 1;
                let value_start = offset;
                while offset < bytes.len() && bytes[offset] != quote {
                    offset += 1;
                }
                value = decode_entities(&source[value_start..offset]);
                offset += 1;
            } else {
                let value_start = offset;
                while offset < bytes.len() && !bytes[offset].is_ascii_whitespace() && bytes[offset] != b'>' {
                    offset += 1;
                }
                value = decode_entities(&source[value_start..offset]);
            }
        }
        attributes.push((name.to_owned(), value));
    }
    attributes
}

fn decode_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(offset) = rest.find('&') {
        out.push_str(&rest[..offset]);
        rest = &rest[offset..];
        let mut consumed = false;
        for (entity, replacement) in [("&amp;", "&"), ("&quot;", "\""), ("&#39;", "'"), ("&lt;", "<"), ("&gt;", ">")] {
            if let Some(tail) = rest.strip_prefix(entity) {
                out.push_str(replacement);
                rest = tail;
                consumed = true;
                break;
            }
        }
        if !consumed {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn qr(request: &Request) -> Fallible {
    let query = Query::parse(request)?;
    let text = query.required_text("text", 1, 512)?;
    let size = query.number("size", 400, 1..=1000)?;
    let margin = query.number("margin", 1, 0..=10)?;
    let download = query.boolean("download", false)?;

    let data = qr_png(text, size as u32, margin as usize)
        .map_err(|_| worker::Error::RustError("the QR code could not be rendered".into()))?;
    let mut response = picture(data, "image/png", CACHE_SIX_WEEKS)?;
    if download {
        response.headers_mut().set("Content-Disposition", "attachment; filename=\"qr.png\"")?;
    }
    Ok(response)
}

fn qr_png(text: &str, size: u32, margin: usize) -> std::result::Result<Vec<u8>, ImageError> {
    let code = super::qr::encode(text);
    let mut path = String::new();
    for y in 0..code.size {
        for x in 0..code.size {
            if code.dark(x, y) {
                write!(&mut path, "M{} {}h1v1h-1Z", x + margin, y + margin).expect("String writes cannot fail");
            }
        }
    }
    let side = ((code.size + 2 * margin) * 15) as u32;
    let limits = Limits { width: 50_000, height: 50_000, memory: 32 * 1024 * 1024 };
    Canvas::blank(side, side, "#ffffff", limits)?
        .draw(Drawing::Path { data: path, color: "#000000".to_owned(), x: 0.0, y: 0.0, scale: 15.0 })?
        .apply(Transform { width: size, height: size, ..Transform::default() })?
        .encode(OutputFormat::Png, Some(90))
}

/// The configured browser service, or the response that says why a screenshot
/// cannot be rendered.
///
/// `_APP_BROWSER_HOST` is trusted configuration like the reference's own
/// default (`http://appwrite-browser:3000/v1`), so an internal hostname is
/// allowed; it must still be an absolute `http(s)` URL. A missing service is
/// the documented `404 avatar_remote_url_failed`; an unusable value is a
/// capability error, not a bad request and not a 500.
fn browser_service(env: &Env) -> Result<std::result::Result<String, Response>> {
    let Some(host) = env.var("_APP_BROWSER_HOST").ok().map(|value| value.to_string()).filter(|value| !value.is_empty())
    else {
        return Ok(Err(http::error(
            404,
            "avatar_remote_url_failed",
            "Screenshot generation failed: no browser service is configured (_APP_BROWSER_HOST).",
        )?));
    };
    let usable = Url::parse(&host).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some());
    if !usable {
        return Ok(Err(unsupported(
            "Screenshot generation is unavailable: _APP_BROWSER_HOST must be an absolute http(s) URL.",
        )?));
    }
    Ok(Ok(host))
}

async fn screenshot(request: &Request, env: &Env) -> Fallible {
    let query = Query::parse(request)?;
    let url = query.required_text("url", 1, 2048)?;
    let Some(url) = public_url(url) else { return Ok(invalid("url")) };
    let headers = screenshot_headers(&query)?;
    let viewport_width = query.number("viewportWidth", 1280, 1..=1920)?;
    let viewport_height = query.number("viewportHeight", 720, 1..=1080)?;
    let scale = query.decimal("scale", 1.0, 0.1..=3.0)?;
    let theme = query.text_or("theme", "light", 5)?;
    if !matches!(theme, "light" | "dark") {
        return Ok(invalid("theme"));
    }
    let user_agent = query.text_or("userAgent", "", 512)?;
    let fullpage = query.boolean("fullpage", false)?;
    let locale = query.text_or("locale", "", 10)?;
    let timezone = query.text_or("timezone", "", 64)?;
    if !timezone.is_empty() && TIMEZONES.binary_search(&timezone).is_err() {
        return Ok(invalid("timezone"));
    }
    let latitude = query.decimal("latitude", 0.0, -90.0..=90.0)?;
    let longitude = query.decimal("longitude", 0.0, -180.0..=180.0)?;
    let accuracy = query.decimal("accuracy", 0.0, 0.0..=100_000.0)?;
    let touch = query.boolean("touch", false)?;
    let sleep = query.number("sleep", 0, 0..=10)?;
    let width = query.number("width", 0, 0..=2000)?;
    let height = query.number("height", 0, 0..=2000)?;
    let quality = query.number("quality", -1, -1..=100)?;
    let output = query.text_or("output", "", 8)?;
    if output != "" && output != "auto" && !SCREENSHOT_OUTPUTS.iter().any(|(name, _)| *name == output) {
        return Ok(invalid("output"));
    }
    let permissions = query
        .array("permissions")?
        .into_iter()
        .map(|permission| {
            SCREENSHOT_PERMISSIONS
                .contains(&permission.as_str())
                .then_some(permission)
                .ok_or_else(|| invalid("permissions"))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;

    if output == "heic" {
        return Ok(unsupported(HEIC_OUTPUT)?);
    }

    // The browser service is a separate deployment, as in the reference. Check
    // it before any outbound request so an unconfigured deployment answers
    // deterministically without probing the target URL first.
    let host = match browser_service(env)? {
        Ok(host) => host,
        Err(response) => return Ok(response),
    };
    // Validate the redirect chain here rather than trusting the browser
    // service to apply a destination policy this repository cannot see.
    let url = match screenshot_destination(&url).await? {
        Ok(url) => url,
        Err(response) => return Ok(response),
    };
    let mut config = Map::new();
    config.insert("url".into(), json!(url.as_str()));
    config.insert("theme".into(), json!(theme));
    config.insert("headers".into(), Value::Object(headers));
    config.insert("sleep".into(), json!(sleep * 1000));
    config.insert("waitUntil".into(), json!("load"));
    // The worker already resolved the redirect chain, so the browser must load
    // this exact URL. The deployment must also enforce the same private-address
    // block on the browser service's own egress and subresource requests: this
    // process cannot inspect those.
    config.insert("allowRedirects".into(), json!(false));
    config.insert("viewport".into(), json!({"width": viewport_width, "height": viewport_height}));
    if scale != 1.0 {
        config.insert("deviceScaleFactor".into(), json!(scale));
    }
    if !user_agent.is_empty() {
        config.insert("userAgent".into(), json!(user_agent));
    }
    if fullpage {
        config.insert("fullPage".into(), json!(true));
    }
    if !locale.is_empty() {
        config.insert("locale".into(), json!(locale));
    }
    if !timezone.is_empty() {
        config.insert("timezoneId".into(), json!(timezone));
    }
    if latitude != 0.0 || longitude != 0.0 {
        config
            .insert("geolocation".into(), json!({"latitude": latitude, "longitude": longitude, "accuracy": accuracy}));
    }
    if touch {
        config.insert("hasTouch".into(), json!(true));
    }
    if !permissions.is_empty() {
        config.insert("permissions".into(), json!(permissions));
    }

    let endpoint = format!("{}/screenshots", host.trim_end_matches('/'));
    let request_headers = Headers::new();
    request_headers.set("Content-Type", "application/json")?;
    let mut init = RequestInit::new();
    // `_APP_BROWSER_HOST` is trusted configuration, but a redirect there would
    // move the request to an address this worker never validated. Workerd only
    // accepts `follow`/`manual` on a constructed Request, so the response is
    // checked below and any redirect is refused instead of followed.
    init.with_method(Method::Post)
        .with_redirect(RequestRedirect::Manual)
        .with_headers(request_headers)
        .with_body(Some(Value::Object(config).to_string().into()));
    let Ok(browser_request) = Request::new_with_init(&endpoint, &init) else {
        return screenshot_failed("the screenshot service is unavailable");
    };
    let mut response = match Fetch::Request(browser_request).send().await {
        Ok(response) => response,
        Err(_) => return screenshot_failed("the screenshot service is unavailable"),
    };
    if (300..400).contains(&response.status_code()) {
        return screenshot_failed("the screenshot service redirected the request");
    }
    if !(200..300).contains(&response.status_code()) {
        return screenshot_failed("the screenshot service rejected the request");
    }
    let Some(screenshot) = read_body(&mut response, FETCH_LIMIT).await? else {
        return screenshot_failed("the screenshot service returned no image");
    };
    if screenshot.is_empty() {
        return screenshot_failed("the screenshot service returned no image");
    }

    let accept = request.headers().get("accept")?.unwrap_or_default();
    let negotiated = output == "auto";
    let output = if negotiated {
        negotiated_output(&accept)
    } else if output.is_empty() {
        OutputFormat::Png
    } else {
        match output.parse::<OutputFormat>() {
            Ok(output) => output,
            Err(_) => return Ok(invalid("output")),
        }
    };
    let data = match transform(&screenshot, width as u32, height as u32, output, quality_of(quality)) {
        Ok(data) => data,
        Err(error) => {
            if let Some(response) = unavailable(&error)? {
                return Ok(response);
            }
            return Ok(image_not_found()?);
        }
    };
    let mut response = picture(data, media_type(output), CACHE_MONTH)?;
    if negotiated {
        response.headers_mut().set("Vary", "Accept")?;
    }
    Ok(response)
}

/// Follows a page's redirect chain in the worker, checking every hop against
/// the public-destination policy, and returns the final URL for the browser.
async fn screenshot_destination(url: &Url) -> Result<std::result::Result<Url, Response>> {
    let mut current = url.clone();
    for hop in 0..=MAX_REDIRECTS {
        let Some(valid) = public_url(current.as_str()) else {
            return Ok(Err(if hop == 0 {
                invalid("url")
            } else {
                http::error(
                    404,
                    "avatar_remote_url_failed",
                    "Screenshot generation failed: the page redirected to a non-public address.",
                )?
            }));
        };
        let headers = Headers::new();
        headers.set("User-Agent", &format!("Appwrite-Server v{}. Please report abuse at ", http::API_VERSION))?;
        let mut init = RequestInit::new();
        init.with_method(Method::Get).with_redirect(RequestRedirect::Manual).with_headers(headers);
        let Ok(request) = Request::new_with_init(valid.as_str(), &init) else {
            return Ok(Err(remote_url_failed()?));
        };
        let response = match Fetch::Request(request).send().await {
            Ok(response) => response,
            Err(_) => {
                return Ok(Err(http::error(
                    404,
                    "avatar_remote_url_failed",
                    "Screenshot generation failed: the page could not be reached.",
                )?));
            }
        };
        if !(300..400).contains(&response.status_code()) {
            return Ok(Ok(valid));
        }
        let location = response.headers().get("Location")?.unwrap_or_default();
        if location.is_empty() {
            return Ok(Ok(valid));
        }
        current = match valid.join(&location) {
            Ok(next) => next,
            Err(_) => {
                return Ok(Err(http::error(
                    404,
                    "avatar_remote_url_failed",
                    "Screenshot generation failed: the page redirected to an invalid address.",
                )?));
            }
        };
    }
    Ok(Err(http::error(404, "avatar_remote_url_failed", "Screenshot generation failed: too many redirects.")?))
}

/// A fixed failure category: transport errors and upstream responses can name
/// internal hosts or carry provider bodies, so they are never echoed.
fn screenshot_failed(category: &'static str) -> Fallible {
    Ok(http::error(404, "avatar_remote_url_failed", &format!("Screenshot generation failed: {category}."))?)
}

fn screenshot_headers(query: &Query) -> std::result::Result<Map<String, Value>, Response> {
    let mut headers = Map::new();
    for (name, value) in query.object("headers")? {
        if !SCREENSHOT_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(invalid("headers"));
        }
        if value.is_empty()
            || value.len() > SCREENSHOT_HEADER_LIMIT
            || !value.bytes().all(|byte| (0x20..=0x7E).contains(&byte))
        {
            return Err(invalid("headers"));
        }
        headers.insert(name, json!(value));
    }
    Ok(headers)
}

fn negotiated_output(accept: &str) -> OutputFormat {
    [OutputFormat::Avif, OutputFormat::Webp]
        .into_iter()
        .find(|candidate| {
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
        .unwrap_or(OutputFormat::Png)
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

/// Validates a caller-supplied URL against the reference `PublicURL` policy: an
/// absolute `http(s)` URL on a known public domain or a public address.
///
/// The Workers runtime resolves and connects in one step, so a hostname is
/// checked here but its DNS answer at connect time cannot be pinned the way the
/// reference client pins it. See the module notes.
pub(super) fn public_url(value: &str) -> Option<Url> {
    let url = absolute_url(value)?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.host()? {
        Host::Domain(domain) => {
            let domain = domain.trim_end_matches('.');
            utopia_domains::Domain::new(domain).ok().filter(|domain| domain.is_known())?;
        }
        Host::Ipv4(address) if private_v4(address) => return None,
        Host::Ipv6(address) if private_v6(address) => return None,
        Host::Ipv4(_) | Host::Ipv6(_) => {}
    }
    Some(url)
}

fn private_v4(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_documentation()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] == 0
        || octets[0] >= 240
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && matches!(octets[1], 18 | 19))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
}

fn private_v6(address: Ipv6Addr) -> bool {
    let octets = address.octets();
    address.is_loopback()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] & 0xFE == 0xFC
        || octets[0] == 0xFE && octets[1] & 0xC0 == 0x80
        || (octets[0], octets[1]) == (0x20, 0x01) && octets[2..4] == [0x0D, 0xB8]
        || address.to_ipv4_mapped().is_some_and(private_v4)
}

struct Fetched {
    url: Url,
    status: u16,
    body: Vec<u8>,
}

/// Fetches a URL, validating every redirect target before it is requested, and
/// refuses a body larger than `limit`.
///
/// `Ok(None)` is a transport failure; the caller decides which reference error
/// that maps to.
async fn fetch(url: &Url, limit: usize) -> Result<Option<Fetched>> {
    let mut current = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let Some(valid) = public_url(current.as_str()) else { return Ok(None) };
        let headers = Headers::new();
        headers.set("User-Agent", &format!("Appwrite-Server v{}. Please report abuse at ", http::API_VERSION))?;
        let mut init = RequestInit::new();
        init.with_method(Method::Get).with_redirect(RequestRedirect::Manual).with_headers(headers);
        let Ok(request) = Request::new_with_init(valid.as_str(), &init) else { return Ok(None) };
        let mut response = match Fetch::Request(request).send().await {
            Ok(response) => response,
            Err(_) => return Ok(None),
        };
        let status = response.status_code();
        if (300..400).contains(&status) {
            let location = response.headers().get("Location")?.unwrap_or_default();
            if location.is_empty() {
                return Ok(Some(Fetched { url: valid, status, body: Vec::new() }));
            }
            let Ok(next) = valid.join(&location) else { return Ok(None) };
            current = next;
            continue;
        }
        if response
            .headers()
            .get("Content-Length")?
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|size| size > limit)
        {
            return Ok(None);
        }
        let Some(body) = read_body(&mut response, limit).await? else {
            return Ok(None);
        };
        return Ok(Some(Fetched { url: valid, status, body }));
    }
    Ok(None)
}

/// Reads at most `limit` bytes from a response body.
async fn read_body(response: &mut Response, limit: usize) -> Result<Option<Vec<u8>>> {
    let Ok(mut stream) = response.stream() else {
        let body = response.bytes().await?;
        return Ok((body.len() <= limit).then_some(body));
    };
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { return Ok(None) };
        if body.len() + chunk.len() > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// Fetches a picture provider's URL and returns its bytes on a 200.
pub(super) async fn fetch_picture(value: &str) -> Result<Option<Vec<u8>>> {
    let Some(url) = public_url(value) else { return Ok(None) };
    match fetch(&url, FETCH_LIMIT).await? {
        Some(fetched) if fetched.status == 200 && !fetched.body.is_empty() => Ok(Some(fetched.body)),
        _ => Ok(None),
    }
}

/// Builds a binary response with the reference cache and content type headers.
pub(super) fn picture(data: Vec<u8>, content_type: &str, cache: &str) -> Result<Response> {
    let mut response = Response::from_bytes(data)?;
    let headers = response.headers_mut();
    headers.set("Content-Type", content_type)?;
    headers.set("Cache-Control", cache)?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    Ok(response)
}

/// The reference `SvgSanitizer` allowlist, reduced to drawing elements and
/// attributes: no scripts, styles, event handlers, images or external links, so
/// the result is inert wherever it is embedded.
fn sanitize_svg(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut stack: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    let mut root = false;
    let mut offset = 0;
    while offset < text.len() {
        if out.len() > text.len() * 2 + 4096 {
            return None;
        }
        if text.as_bytes()[offset] != b'<' {
            let end = text[offset..].find('<').map_or(text.len(), |index| offset + index);
            let raw = &text[offset..end];
            if skipped > 0 {
                // Inside a dropped element: keep nothing.
            } else if stack.is_empty() {
                if !raw.trim().is_empty() {
                    return None;
                }
            } else {
                escape_text(raw, &mut out);
            }
            offset = end;
            continue;
        }
        if text[offset..].starts_with("<!--") {
            offset = text[offset + 4..].find("-->")? + offset + 7;
        } else if text[offset..].starts_with("<![CDATA[") {
            if skipped == 0 && stack.is_empty() {
                return None;
            }
            let end = text[offset + 9..].find("]]>")? + offset + 12;
            if skipped == 0 {
                escape_text(&text[offset + 9..end - 3], &mut out);
            }
            offset = end;
        } else if text[offset..].starts_with("<!") || text[offset..].starts_with("<?") {
            // A DTD can declare entities; processing instructions can be a
            // stylesheet. Neither has a place in an avatar.
            return None;
        } else if text[offset..].starts_with("</") {
            let (name, next) = xml_name(text, offset + 2)?;
            let end = skip_space(text.as_bytes(), next);
            if text.as_bytes().get(end) != Some(&b'>') {
                return None;
            }
            offset = end + 1;
            if skipped > 0 {
                skipped -= 1;
            } else {
                let open = stack.pop()?;
                if name != open {
                    return None;
                }
                out.push_str("</");
                out.push_str(&open);
                out.push('>');
            }
        } else {
            let (name, mut next) = xml_name(text, offset + 1)?;
            let mut attributes = Vec::new();
            let self_closing;
            loop {
                next = skip_space(text.as_bytes(), next);
                match text.as_bytes().get(next) {
                    Some(b'>') => {
                        self_closing = false;
                        next += 1;
                        break;
                    }
                    Some(b'/') if text.as_bytes().get(next + 1) == Some(&b'>') => {
                        self_closing = true;
                        next += 2;
                        break;
                    }
                    Some(_) => {
                        let (attribute, after) = xml_name(text, next)?;
                        let mut cursor = skip_space(text.as_bytes(), after);
                        if text.as_bytes().get(cursor) != Some(&b'=') {
                            return None;
                        }
                        cursor = skip_space(text.as_bytes(), cursor + 1);
                        let quote = *text.as_bytes().get(cursor)?;
                        if quote != b'"' && quote != b'\'' {
                            return None;
                        }
                        cursor += 1;
                        let value_start = cursor;
                        while text.as_bytes().get(cursor).is_some_and(|byte| *byte != quote) {
                            if text.as_bytes()[cursor] == b'<' {
                                return None;
                            }
                            cursor += 1;
                        }
                        if text.as_bytes().get(cursor) != Some(&quote) {
                            return None;
                        }
                        let value = decode_entities(&text[value_start..cursor]);
                        if !value.chars().all(|character| !character.is_control() || character.is_whitespace()) {
                            return None;
                        }
                        attributes.push((attribute, value));
                        next = cursor + 1;
                    }
                    None => return None,
                }
            }
            if skipped > 0 {
                if !self_closing {
                    skipped += 1;
                }
                offset = next;
                continue;
            }
            let Some(element) = allowed_element(&name) else {
                // A disallowed element is dropped together with its subtree,
                // which is what the reference sanitizer does.
                if !self_closing {
                    skipped = 1;
                }
                offset = next;
                continue;
            };
            if stack.is_empty() && root {
                return None;
            }
            if !root {
                if element != "svg" {
                    return None;
                }
                root = true;
            }
            out.push('<');
            out.push_str(element);
            for (attribute, value) in attributes {
                if !allowed_attribute(&attribute, &value) {
                    continue;
                }
                out.push(' ');
                out.push_str(&attribute);
                out.push_str("=\"");
                escape_attribute(&value, &mut out);
                out.push('"');
            }
            if self_closing {
                out.push_str("/>");
            } else {
                out.push('>');
                stack.push(element.to_owned());
            }
            offset = next;
        }
    }
    if !root || !stack.is_empty() {
        return None;
    }
    Some(out.into_bytes())
}

fn xml_name(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut end = start;
    while bytes.get(end).is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')) {
        end += 1;
    }
    (end > start).then(|| (text[start..end].to_owned(), end))
}

fn skip_space(bytes: &[u8], mut offset: usize) -> usize {
    while bytes.get(offset).is_some_and(u8::is_ascii_whitespace) {
        offset += 1;
    }
    offset
}

fn allowed_element(name: &str) -> Option<&'static str> {
    const ELEMENTS: [&str; 27] = [
        "svg",
        "g",
        "path",
        "rect",
        "circle",
        "ellipse",
        "line",
        "polyline",
        "polygon",
        "defs",
        "linearGradient",
        "radialGradient",
        "stop",
        "clipPath",
        "mask",
        "title",
        "desc",
        "use",
        "symbol",
        "pattern",
        "text",
        "tspan",
        "filter",
        "feGaussianBlur",
        "feColorMatrix",
        "feOffset",
        "feBlend",
    ];
    let local = name.rsplit(':').next().unwrap_or(name);
    ELEMENTS.iter().copied().find(|element| element.eq_ignore_ascii_case(local))
}

fn allowed_attribute(name: &str, value: &str) -> bool {
    const ATTRIBUTES: [&str; 43] = [
        "d",
        "fill",
        "fill-opacity",
        "fill-rule",
        "stroke",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-dasharray",
        "stroke-dashoffset",
        "stroke-opacity",
        "stroke-miterlimit",
        "opacity",
        "transform",
        "gradientTransform",
        "gradientUnits",
        "patternUnits",
        "patternContentUnits",
        "clipPathUnits",
        "maskUnits",
        "maskContentUnits",
        "filterUnits",
        "viewBox",
        "preserveAspectRatio",
        "xmlns",
        "version",
        "width",
        "height",
        "x",
        "y",
        "x1",
        "y1",
        "x2",
        "y2",
        "cx",
        "cy",
        "r",
        "rx",
        "ry",
        "points",
        "offset",
        "stop-color",
        "stop-opacity",
    ];
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("on") || lower.contains(':') || !ATTRIBUTES.contains(&lower.as_str()) {
        return false;
    }
    let lower_value = value.to_ascii_lowercase();
    if lower_value.contains("javascript:") || lower_value.contains("data:") || lower_value.contains("expression(") {
        return false;
    }
    if let Some(start) = lower_value.find("url(") {
        let reference = &lower_value[start..];
        if !reference.starts_with("url(#") || !reference.contains(')') {
            return false;
        }
    }
    true
}

fn escape_text(text: &str, out: &mut String) {
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
}

fn escape_attribute(value: &str, out: &mut String) {
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
    }
}

/// IANA time zone identifiers, as `timezone_identifiers_list()` returns them.
const TIMEZONES: [&str; 497] = [
    "Africa/Abidjan",
    "Africa/Accra",
    "Africa/Addis_Ababa",
    "Africa/Algiers",
    "Africa/Asmara",
    "Africa/Bamako",
    "Africa/Bangui",
    "Africa/Banjul",
    "Africa/Bissau",
    "Africa/Blantyre",
    "Africa/Brazzaville",
    "Africa/Bujumbura",
    "Africa/Cairo",
    "Africa/Casablanca",
    "Africa/Ceuta",
    "Africa/Conakry",
    "Africa/Dakar",
    "Africa/Dar_es_Salaam",
    "Africa/Djibouti",
    "Africa/Douala",
    "Africa/El_Aaiun",
    "Africa/Freetown",
    "Africa/Gaborone",
    "Africa/Harare",
    "Africa/Johannesburg",
    "Africa/Juba",
    "Africa/Kampala",
    "Africa/Khartoum",
    "Africa/Kigali",
    "Africa/Kinshasa",
    "Africa/Lagos",
    "Africa/Libreville",
    "Africa/Lome",
    "Africa/Luanda",
    "Africa/Lubumbashi",
    "Africa/Lusaka",
    "Africa/Malabo",
    "Africa/Maputo",
    "Africa/Maseru",
    "Africa/Mbabane",
    "Africa/Mogadishu",
    "Africa/Monrovia",
    "Africa/Nairobi",
    "Africa/Ndjamena",
    "Africa/Niamey",
    "Africa/Nouakchott",
    "Africa/Ouagadougou",
    "Africa/Porto-Novo",
    "Africa/Sao_Tome",
    "Africa/Timbuktu",
    "Africa/Tripoli",
    "Africa/Tunis",
    "Africa/Windhoek",
    "America/Adak",
    "America/Anchorage",
    "America/Anguilla",
    "America/Antigua",
    "America/Araguaina",
    "America/Argentina/Buenos_Aires",
    "America/Argentina/Catamarca",
    "America/Argentina/Cordoba",
    "America/Argentina/Jujuy",
    "America/Argentina/La_Rioja",
    "America/Argentina/Mendoza",
    "America/Argentina/Rio_Gallegos",
    "America/Argentina/Salta",
    "America/Argentina/San_Juan",
    "America/Argentina/San_Luis",
    "America/Argentina/Tucuman",
    "America/Argentina/Ushuaia",
    "America/Aruba",
    "America/Asuncion",
    "America/Atikokan",
    "America/Atka",
    "America/Bahia",
    "America/Bahia_Banderas",
    "America/Barbados",
    "America/Belem",
    "America/Belize",
    "America/Blanc-Sablon",
    "America/Boa_Vista",
    "America/Bogota",
    "America/Boise",
    "America/Cambridge_Bay",
    "America/Campo_Grande",
    "America/Cancun",
    "America/Caracas",
    "America/Cayenne",
    "America/Cayman",
    "America/Chicago",
    "America/Chihuahua",
    "America/Ciudad_Juarez",
    "America/Coral_Harbour",
    "America/Costa_Rica",
    "America/Coyhaique",
    "America/Creston",
    "America/Cuiaba",
    "America/Curacao",
    "America/Danmarkshavn",
    "America/Dawson",
    "America/Dawson_Creek",
    "America/Denver",
    "America/Detroit",
    "America/Dominica",
    "America/Edmonton",
    "America/Eirunepe",
    "America/El_Salvador",
    "America/Ensenada",
    "America/Fort_Nelson",
    "America/Fortaleza",
    "America/Glace_Bay",
    "America/Goose_Bay",
    "America/Grand_Turk",
    "America/Grenada",
    "America/Guadeloupe",
    "America/Guatemala",
    "America/Guayaquil",
    "America/Guyana",
    "America/Halifax",
    "America/Havana",
    "America/Hermosillo",
    "America/Indiana/Indianapolis",
    "America/Indiana/Knox",
    "America/Indiana/Marengo",
    "America/Indiana/Petersburg",
    "America/Indiana/Tell_City",
    "America/Indiana/Vevay",
    "America/Indiana/Vincennes",
    "America/Indiana/Winamac",
    "America/Inuvik",
    "America/Iqaluit",
    "America/Jamaica",
    "America/Juneau",
    "America/Kentucky/Louisville",
    "America/Kentucky/Monticello",
    "America/Kralendijk",
    "America/La_Paz",
    "America/Lima",
    "America/Los_Angeles",
    "America/Lower_Princes",
    "America/Maceio",
    "America/Managua",
    "America/Manaus",
    "America/Marigot",
    "America/Martinique",
    "America/Matamoros",
    "America/Mazatlan",
    "America/Menominee",
    "America/Merida",
    "America/Metlakatla",
    "America/Mexico_City",
    "America/Miquelon",
    "America/Moncton",
    "America/Monterrey",
    "America/Montevideo",
    "America/Montreal",
    "America/Montserrat",
    "America/Nassau",
    "America/New_York",
    "America/Nipigon",
    "America/Nome",
    "America/Noronha",
    "America/North_Dakota/Beulah",
    "America/North_Dakota/Center",
    "America/North_Dakota/New_Salem",
    "America/Nuuk",
    "America/Ojinaga",
    "America/Panama",
    "America/Pangnirtung",
    "America/Paramaribo",
    "America/Phoenix",
    "America/Port-au-Prince",
    "America/Port_of_Spain",
    "America/Porto_Acre",
    "America/Porto_Velho",
    "America/Puerto_Rico",
    "America/Punta_Arenas",
    "America/Rainy_River",
    "America/Rankin_Inlet",
    "America/Recife",
    "America/Regina",
    "America/Resolute",
    "America/Rio_Branco",
    "America/Santa_Isabel",
    "America/Santarem",
    "America/Santiago",
    "America/Santo_Domingo",
    "America/Sao_Paulo",
    "America/Scoresbysund",
    "America/Shiprock",
    "America/Sitka",
    "America/St_Barthelemy",
    "America/St_Johns",
    "America/St_Kitts",
    "America/St_Lucia",
    "America/St_Thomas",
    "America/St_Vincent",
    "America/Swift_Current",
    "America/Tegucigalpa",
    "America/Thule",
    "America/Thunder_Bay",
    "America/Tijuana",
    "America/Toronto",
    "America/Tortola",
    "America/Vancouver",
    "America/Virgin",
    "America/Whitehorse",
    "America/Winnipeg",
    "America/Yakutat",
    "America/Yellowknife",
    "Antarctica/Casey",
    "Antarctica/Davis",
    "Antarctica/DumontDUrville",
    "Antarctica/Macquarie",
    "Antarctica/Mawson",
    "Antarctica/McMurdo",
    "Antarctica/Palmer",
    "Antarctica/Rothera",
    "Antarctica/Syowa",
    "Antarctica/Troll",
    "Antarctica/Vostok",
    "Arctic/Longyearbyen",
    "Asia/Aden",
    "Asia/Almaty",
    "Asia/Amman",
    "Asia/Anadyr",
    "Asia/Aqtau",
    "Asia/Aqtobe",
    "Asia/Ashgabat",
    "Asia/Atyrau",
    "Asia/Baghdad",
    "Asia/Bahrain",
    "Asia/Baku",
    "Asia/Bangkok",
    "Asia/Barnaul",
    "Asia/Beirut",
    "Asia/Bishkek",
    "Asia/Brunei",
    "Asia/Chita",
    "Asia/Choibalsan",
    "Asia/Chongqing",
    "Asia/Colombo",
    "Asia/Damascus",
    "Asia/Dhaka",
    "Asia/Dili",
    "Asia/Dubai",
    "Asia/Dushanbe",
    "Asia/Famagusta",
    "Asia/Gaza",
    "Asia/Harbin",
    "Asia/Hebron",
    "Asia/Ho_Chi_Minh",
    "Asia/Hong_Kong",
    "Asia/Hovd",
    "Asia/Irkutsk",
    "Asia/Istanbul",
    "Asia/Jakarta",
    "Asia/Jayapura",
    "Asia/Jerusalem",
    "Asia/Kabul",
    "Asia/Kamchatka",
    "Asia/Karachi",
    "Asia/Kashgar",
    "Asia/Kathmandu",
    "Asia/Khandyga",
    "Asia/Kolkata",
    "Asia/Krasnoyarsk",
    "Asia/Kuala_Lumpur",
    "Asia/Kuching",
    "Asia/Kuwait",
    "Asia/Macau",
    "Asia/Magadan",
    "Asia/Makassar",
    "Asia/Manila",
    "Asia/Muscat",
    "Asia/Nicosia",
    "Asia/Novokuznetsk",
    "Asia/Novosibirsk",
    "Asia/Omsk",
    "Asia/Oral",
    "Asia/Phnom_Penh",
    "Asia/Pontianak",
    "Asia/Pyongyang",
    "Asia/Qatar",
    "Asia/Qostanay",
    "Asia/Qyzylorda",
    "Asia/Riyadh",
    "Asia/Sakhalin",
    "Asia/Samarkand",
    "Asia/Seoul",
    "Asia/Shanghai",
    "Asia/Singapore",
    "Asia/Srednekolymsk",
    "Asia/Taipei",
    "Asia/Tashkent",
    "Asia/Tbilisi",
    "Asia/Tehran",
    "Asia/Tel_Aviv",
    "Asia/Thimphu",
    "Asia/Tokyo",
    "Asia/Tomsk",
    "Asia/Ulaanbaatar",
    "Asia/Urumqi",
    "Asia/Ust-Nera",
    "Asia/Vientiane",
    "Asia/Vladivostok",
    "Asia/Yakutsk",
    "Asia/Yangon",
    "Asia/Yekaterinburg",
    "Asia/Yerevan",
    "Atlantic/Azores",
    "Atlantic/Bermuda",
    "Atlantic/Canary",
    "Atlantic/Cape_Verde",
    "Atlantic/Faroe",
    "Atlantic/Jan_Mayen",
    "Atlantic/Madeira",
    "Atlantic/Reykjavik",
    "Atlantic/South_Georgia",
    "Atlantic/St_Helena",
    "Atlantic/Stanley",
    "Australia/Adelaide",
    "Australia/Brisbane",
    "Australia/Broken_Hill",
    "Australia/Canberra",
    "Australia/Currie",
    "Australia/Darwin",
    "Australia/Eucla",
    "Australia/Hobart",
    "Australia/Lindeman",
    "Australia/Lord_Howe",
    "Australia/Melbourne",
    "Australia/Perth",
    "Australia/Sydney",
    "Australia/Yancowinna",
    "CET",
    "CST6CDT",
    "EET",
    "EST",
    "EST5EDT",
    "Etc/GMT",
    "Etc/GMT+0",
    "Etc/GMT+1",
    "Etc/GMT+10",
    "Etc/GMT+11",
    "Etc/GMT+12",
    "Etc/GMT+2",
    "Etc/GMT+3",
    "Etc/GMT+4",
    "Etc/GMT+5",
    "Etc/GMT+6",
    "Etc/GMT+7",
    "Etc/GMT+8",
    "Etc/GMT+9",
    "Etc/GMT-0",
    "Etc/GMT-1",
    "Etc/GMT-10",
    "Etc/GMT-11",
    "Etc/GMT-12",
    "Etc/GMT-13",
    "Etc/GMT-14",
    "Etc/GMT-2",
    "Etc/GMT-3",
    "Etc/GMT-4",
    "Etc/GMT-5",
    "Etc/GMT-6",
    "Etc/GMT-7",
    "Etc/GMT-8",
    "Etc/GMT-9",
    "Etc/GMT0",
    "Etc/Greenwich",
    "Etc/UCT",
    "Etc/UTC",
    "Etc/Universal",
    "Etc/Zulu",
    "Europe/Amsterdam",
    "Europe/Andorra",
    "Europe/Astrakhan",
    "Europe/Athens",
    "Europe/Belfast",
    "Europe/Belgrade",
    "Europe/Berlin",
    "Europe/Bratislava",
    "Europe/Brussels",
    "Europe/Bucharest",
    "Europe/Budapest",
    "Europe/Busingen",
    "Europe/Chisinau",
    "Europe/Copenhagen",
    "Europe/Dublin",
    "Europe/Gibraltar",
    "Europe/Guernsey",
    "Europe/Helsinki",
    "Europe/Isle_of_Man",
    "Europe/Istanbul",
    "Europe/Jersey",
    "Europe/Kaliningrad",
    "Europe/Kirov",
    "Europe/Kyiv",
    "Europe/Lisbon",
    "Europe/Ljubljana",
    "Europe/London",
    "Europe/Luxembourg",
    "Europe/Madrid",
    "Europe/Malta",
    "Europe/Mariehamn",
    "Europe/Minsk",
    "Europe/Monaco",
    "Europe/Moscow",
    "Europe/Nicosia",
    "Europe/Oslo",
    "Europe/Paris",
    "Europe/Podgorica",
    "Europe/Prague",
    "Europe/Riga",
    "Europe/Rome",
    "Europe/Samara",
    "Europe/San_Marino",
    "Europe/Sarajevo",
    "Europe/Saratov",
    "Europe/Simferopol",
    "Europe/Skopje",
    "Europe/Sofia",
    "Europe/Stockholm",
    "Europe/Tallinn",
    "Europe/Tirane",
    "Europe/Tiraspol",
    "Europe/Ulyanovsk",
    "Europe/Vaduz",
    "Europe/Vatican",
    "Europe/Vienna",
    "Europe/Vilnius",
    "Europe/Volgograd",
    "Europe/Warsaw",
    "Europe/Zagreb",
    "Europe/Zurich",
    "Factory",
    "GMT",
    "HST",
    "Indian/Antananarivo",
    "Indian/Chagos",
    "Indian/Christmas",
    "Indian/Cocos",
    "Indian/Comoro",
    "Indian/Kerguelen",
    "Indian/Mahe",
    "Indian/Maldives",
    "Indian/Mauritius",
    "Indian/Mayotte",
    "Indian/Reunion",
    "MET",
    "MST",
    "MST7MDT",
    "PST8PDT",
    "Pacific/Apia",
    "Pacific/Auckland",
    "Pacific/Bougainville",
    "Pacific/Chatham",
    "Pacific/Chuuk",
    "Pacific/Easter",
    "Pacific/Efate",
    "Pacific/Fakaofo",
    "Pacific/Fiji",
    "Pacific/Funafuti",
    "Pacific/Galapagos",
    "Pacific/Gambier",
    "Pacific/Guadalcanal",
    "Pacific/Guam",
    "Pacific/Honolulu",
    "Pacific/Johnston",
    "Pacific/Kanton",
    "Pacific/Kiritimati",
    "Pacific/Kosrae",
    "Pacific/Kwajalein",
    "Pacific/Majuro",
    "Pacific/Marquesas",
    "Pacific/Midway",
    "Pacific/Nauru",
    "Pacific/Niue",
    "Pacific/Norfolk",
    "Pacific/Noumea",
    "Pacific/Pago_Pago",
    "Pacific/Palau",
    "Pacific/Pitcairn",
    "Pacific/Pohnpei",
    "Pacific/Port_Moresby",
    "Pacific/Rarotonga",
    "Pacific/Saipan",
    "Pacific/Samoa",
    "Pacific/Tahiti",
    "Pacific/Tarawa",
    "Pacific/Tongatapu",
    "Pacific/Wake",
    "Pacific/Wallis",
    "Pacific/Yap",
    "UTC",
    "WET",
];
