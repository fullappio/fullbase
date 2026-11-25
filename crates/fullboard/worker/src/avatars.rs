//! `/v1/avatars/*`: pictures the platform draws itself, remote icons and
//! profile photos.
//!
//! Avatars are served outside the project API surface: they carry no project
//! context and use the public scope, while the photo routes act on the
//! authenticated account or on a team the caller belongs to.
//!
//! Reference: `src/Appwrite/Platform/Modules/Avatars/Http` and
//! `src/Appwrite/AvatarPhotos`.
//!
//! HEIC/HEIF decoding and HEIC encoding need libheif and an HEVC decoder, which
//! are C dependencies rather than pure Rust. No such codec is in the dependency
//! tree, so a HEIC/HEIF picture or a `heic` screenshot output answers a typed
//! `501 general_service_unsupported` (`HEIC input is not available` /
//! `HEIC output is not available`) instead of a fabricated placeholder.

mod assets;
mod generated;
mod photo;
mod qr;

use std::collections::HashMap;

use worker::{Env, Request, Response, Result, Url};

use crate::http;

/// Whether the request belongs to the avatars service.
///
/// The team photo routes have a historical alias under `/v1/teams/:teamId/photo`;
/// it is claimed here, before the Teams module, and answers exactly like the
/// `/v1/avatars/teams/:teamId/photo` form.
pub fn matches(path: &str) -> bool {
    path.starts_with("/v1/avatars/") || alias(path).is_some()
}

fn alias(path: &str) -> Option<&str> {
    let (team, tail) = path.strip_prefix("/v1/teams/")?.split_once('/')?;
    (!team.is_empty() && tail == "photo").then_some(team)
}

/// Every avatar route starts here. Generated pictures are public; photos are
/// dispatched to [`photo`] and check the account or team role themselves.
pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    if let Some(team) = alias(&path) {
        let Some(route) = photo::Route::team_alias(&request.method(), team) else {
            return http::route_not_found();
        };
        return settle(photo::respond(request, env, route).await);
    }
    let Some(tail) = path.strip_prefix("/v1/avatars/") else {
        return http::route_not_found();
    };
    let tail = tail.trim_end_matches('/');

    if let Some(route) = photo::Route::lookup(&request.method(), tail) {
        return settle(photo::respond(request, env, route).await);
    }
    match generated::Route::lookup(&request.method(), tail) {
        Some(route) => settle(generated::respond(request, env, route).await),
        None => http::route_not_found(),
    }
}

/// A handler's failure: a response the caller should receive, or an error the
/// Worker runtime turns into a 500.
pub(super) enum Failure {
    Client(Response),
    Worker(worker::Error),
}

impl From<Response> for Failure {
    fn from(response: Response) -> Self {
        Self::Client(response)
    }
}

impl From<worker::Error> for Failure {
    fn from(error: worker::Error) -> Self {
        Self::Worker(error)
    }
}

impl From<serde_json::Error> for Failure {
    fn from(error: serde_json::Error) -> Self {
        Self::Worker(error.into())
    }
}

pub(super) fn settle(result: std::result::Result<Response, Failure>) -> Result<Response> {
    match result {
        Ok(response) => Ok(response),
        Err(Failure::Client(response)) => Ok(response),
        Err(Failure::Worker(error)) => Err(error),
    }
}

pub(super) type Fallible = std::result::Result<Response, Failure>;

/// The query string, last value first, as `Utopia\Http\Adapter\Swoole\Request`
/// resolves it.
pub(super) struct Query {
    values: HashMap<String, String>,
}

impl Query {
    pub(super) fn parse(request: &Request) -> Result<Self> {
        let mut values = HashMap::new();
        for (name, value) in request.url()?.query_pairs() {
            values.insert(name.into_owned(), value.into_owned());
        }
        Ok(Self { values })
    }

    pub(super) fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// An optional text parameter. `None` when absent; `Err` when longer than
    /// `max` bytes, shorter than `min`, or not valid UTF-8 (the query string
    /// decoder already guarantees UTF-8).
    pub(super) fn text(&self, name: &str, min: usize, max: usize) -> std::result::Result<Option<&str>, Response> {
        let Some(value) = self.get(name) else { return Ok(None) };
        if value.len() < min || value.len() > max {
            return Err(invalid(name));
        }
        Ok(Some(value))
    }

    /// An optional parameter with a default, as the reference `Action::param`
    /// declarations express it.
    pub(super) fn text_or<'a>(
        &'a self,
        name: &str,
        default: &'a str,
        max: usize,
    ) -> std::result::Result<&'a str, Response> {
        Ok(self.text(name, 0, max)?.unwrap_or(default))
    }

    pub(super) fn required_text<'a>(
        &'a self,
        name: &str,
        min: usize,
        max: usize,
    ) -> std::result::Result<&'a str, Response> {
        self.text(name, min, max)?.ok_or_else(|| invalid(name))
    }

    /// An optional integer in an inclusive range, with a default.
    pub(super) fn number(
        &self,
        name: &str,
        default: i64,
        range: std::ops::RangeInclusive<i64>,
    ) -> std::result::Result<i64, Response> {
        let Some(value) = self.get(name) else { return Ok(default) };
        let parsed = value
            .parse::<i64>()
            .ok()
            .or_else(|| value.parse::<f64>().ok().filter(|number| number.fract() == 0.0).map(|number| number as i64));
        match parsed {
            Some(number) if range.contains(&number) => Ok(number),
            _ => Err(invalid(name)),
        }
    }

    /// An optional decimal in an inclusive range, with a default.
    pub(super) fn decimal(
        &self,
        name: &str,
        default: f64,
        range: std::ops::RangeInclusive<f64>,
    ) -> std::result::Result<f64, Response> {
        let Some(value) = self.get(name) else { return Ok(default) };
        match value.parse::<f64>() {
            Ok(number) if number.is_finite() && range.contains(&number) => Ok(number),
            _ => Err(invalid(name)),
        }
    }

    /// The loose `Utopia\Validator\Boolean` used for query strings.
    pub(super) fn boolean(&self, name: &str, default: bool) -> std::result::Result<bool, Response> {
        let Some(value) = self.get(name) else { return Ok(default) };
        match value {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err(invalid(name)),
        }
    }

    /// Every `name[<key>]` pair, plus a JSON object given as the bare `name`
    /// value, as the SDKs encode an object in a query string.
    pub(super) fn object(&self, name: &str) -> std::result::Result<Vec<(String, String)>, Response> {
        let mut entries = Vec::new();
        if let Some(raw) = self.get(name) {
            let parsed = serde_json::from_str::<serde_json::Value>(raw).map_err(|_| invalid(name))?;
            let serde_json::Value::Object(fields) = parsed else { return Err(invalid(name)) };
            for (key, value) in fields {
                let value = value.as_str().ok_or_else(|| invalid(name))?;
                entries.push((key, value.to_owned()));
            }
        }
        let prefix = format!("{name}[");
        for (key, value) in &self.values {
            if let Some(field) = key.strip_prefix(&prefix).and_then(|key| key.strip_suffix(']')) {
                entries.push((field.to_owned(), value.clone()));
            }
        }
        Ok(entries)
    }

    /// A list parameter, either as a JSON array or as repeated `name[]` values.
    pub(super) fn array(&self, name: &str) -> std::result::Result<Vec<String>, Response> {
        if let Some(raw) = self.get(name) {
            let parsed = serde_json::from_str::<serde_json::Value>(raw).map_err(|_| invalid(name))?;
            let serde_json::Value::Array(items) = parsed else { return Err(invalid(name)) };
            return items
                .into_iter()
                .map(|item| item.as_str().map(str::to_owned).ok_or_else(|| invalid(name)))
                .collect();
        }
        let prefix = format!("{name}[");
        let mut indexed = Vec::new();
        for (key, value) in &self.values {
            if let Some(index) = key.strip_prefix(&prefix).and_then(|key| key.strip_suffix(']')) {
                indexed.push((index.parse::<usize>().unwrap_or(usize::MAX), value.clone()));
            }
        }
        indexed.sort_by_key(|(index, _)| *index);
        Ok(indexed.into_iter().map(|(_, value)| value).collect())
    }
}

pub(super) fn invalid(field: &str) -> Response {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param."))
        .expect("an error response always builds")
}

pub(super) fn avatar_not_found() -> Result<Response> {
    http::error(404, "avatar_not_found", "The requested avatar could not be found.")
}

pub(super) fn image_not_found() -> Result<Response> {
    http::error(404, "avatar_image_not_found", "The requested image was not found at the URL.")
}

pub(super) fn remote_url_failed() -> Result<Response> {
    http::error(404, "avatar_remote_url_failed", "Failed to fetch favicon from the requested URL.")
}

/// The reference 501 for an output this platform has no encoder for.
pub(super) fn unsupported(message: &str) -> Result<Response> {
    http::error(501, "general_service_unsupported", message)
}

/// Percent-decodes one path segment.
pub(super) fn segment(value: &str) -> Option<String> {
    percent_encoding::percent_decode_str(value).decode_utf8().ok().map(|value| value.into_owned())
}

/// Parses an absolute `http(s)` URL, as `Utopia\Validator\URL` does.
pub(super) fn absolute_url(value: &str) -> Option<Url> {
    if value.len() > 2048 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}
