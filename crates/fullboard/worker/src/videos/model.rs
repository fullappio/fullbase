use std::{collections::HashSet, sync::LazyLock};

use serde_json::Value;
use worker::{Date, Result, d1::D1Type};

use crate::{account::iso, permissions, session::SessionUser};

/// Authenticated caller for the Videos module.
///
/// API keys carry their own scope set and bypass document ACLs, matching the
/// reference `Authorization::skip` path. Sessions use the document
/// `$permissions`; guests only have `videos.play`, so they can reach playback
/// routes but never list, read or write a video document.
pub(super) struct Actor {
    pub project: String,
    pub session: Option<SessionUser>,
    pub key: Option<String>,
    pub roles: Vec<String>,
}

impl Actor {
    pub(super) fn is_key(&self) -> bool {
        self.key.is_some()
    }

    pub(super) fn user_id(&self) -> &str {
        self.session.as_ref().map_or("", |session| session.user_id.as_str())
    }

    pub(super) fn roles_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.roles)?)
    }

    pub(super) fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|candidate| candidate == role)
    }

    /// Whether the document ACL grants `action` to one of the caller's roles.
    pub(super) fn permits(&self, document: &Value, action: &str) -> bool {
        if self.is_key() {
            return true;
        }
        document["$permissions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|permission| permissions::parse(permission, false))
            .any(|(grant, role)| {
                let grant = if grant == "write" && matches!(action, "update" | "delete") { action } else { grant };
                grant == action && self.has_role(role)
            })
    }
}

pub(super) enum GrantError {
    Invalid,
    Forbidden,
}

/// Maps the request `permissions` value onto the individual document grants.
///
/// `write` is expanded the same way the reference `Permission::aggregate()`
/// does. Returns `None` when the caller omitted the field, so create can apply
/// its default and update can inherit the current ACL.
pub(super) fn aggregate_permissions(
    values: Option<&Value>,
    actor: &Actor,
) -> std::result::Result<Option<Vec<String>>, GrantError> {
    let Some(values) = values else { return Ok(None) };
    let values = values.as_array().filter(|values| values.len() <= 100).ok_or(GrantError::Invalid)?;
    let mut grants = Vec::new();
    for value in values {
        let (action, role) =
            value.as_str().and_then(|value| permissions::parse(value, false)).ok_or(GrantError::Invalid)?;
        if !actor.is_key() && !actor.has_role(role) {
            return Err(GrantError::Forbidden);
        }
        let actions: &[&str] = if action == "write" { &["update", "delete"] } else { &[action] };
        for action in actions {
            let permission = permissions::format(action, role);
            if !grants.contains(&permission) {
                grants.push(permission);
            }
        }
    }
    Ok(Some(grants))
}

/// Default ACL for a session-created document: full control for its author.
pub(super) fn default_permissions(actor: &Actor) -> Vec<String> {
    if actor.user_id().is_empty() {
        return Vec::new();
    }
    ["read", "update", "delete"]
        .iter()
        .map(|action| permissions::format(action, &format!("user:{}", actor.user_id())))
        .collect()
}

/// Binds a 64-bit integer. `D1Type::Integer` is i32, while sequences,
/// milliseconds and byte sizes can exceed it; SQLite applies numeric affinity.
pub(super) fn number(value: i64) -> D1Type<'static> {
    D1Type::Real(value as f64)
}

pub(super) fn now() -> Result<(String, i64)> {
    let ms = Date::now().as_millis() as i64;
    Ok((iso(ms)?, ms))
}

pub(super) fn text(value: &Value, field: &str) -> String {
    value.get(field).and_then(Value::as_str).unwrap_or_default().to_owned()
}

pub(super) fn integer(value: &Value, field: &str) -> i64 {
    value.get(field).and_then(Value::as_i64).unwrap_or(0)
}

pub(super) fn boolean(value: &Value, field: &str) -> bool {
    value.get(field).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) const STATUS_PENDING: &str = "pending";
pub(super) const STATUS_STARTED: &str = "started";
pub(super) const STATUS_ENDED: &str = "ended";
pub(super) const STATUS_READY: &str = "ready";

pub(super) fn rendition_in_progress(status: &str) -> bool {
    matches!(status, STATUS_STARTED | STATUS_ENDED)
}

pub(super) struct Codec {
    pub id: &'static str,
    pub name: &'static str,
    pub enabled: bool,
    pub outputs: &'static [&'static str],
}

pub(super) const CODECS: &[Codec] = &[
    Codec { id: "h264", name: "H.264", enabled: true, outputs: &["hls", "dash", "cmaf"] },
    Codec { id: "hevc", name: "HEVC", enabled: false, outputs: &["hls", "dash", "cmaf"] },
    Codec { id: "vp9", name: "VP9", enabled: false, outputs: &["dash"] },
];

pub(super) const OUTPUTS: &[&str] = &["hls", "dash", "cmaf"];

pub(super) fn codec(id: &str) -> Option<&'static Codec> {
    let normalized = id.trim().to_ascii_lowercase();
    let normalized = if normalized.is_empty() { "h264" } else { normalized.as_str() };
    CODECS.iter().find(|codec| codec.id == normalized)
}

pub(super) fn caption_languages() -> &'static HashSet<String> {
    static LANGUAGES: LazyLock<HashSet<String>> = LazyLock::new(|| {
        let catalog: Value =
            serde_json::from_str(include_str!("../../data/locale.json")).expect("invalid locale catalog");
        catalog["languages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|language| language.get("code2").and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    });
    &LANGUAGES
}

pub(super) fn valid_caption_code(code: &str) -> bool {
    caption_languages().contains(code)
}

pub(super) const SOURCE_MIME_PREFIXES: &[&str] = &["video/", "audio/"];
pub(super) const SOURCE_MIME_TYPES: &[&str] = &["application/ogg"];
pub(super) const SOURCE_MIME_EXCLUDED: &[&str] =
    &["application/vnd.apple.mpegurl", "application/x-mpegurl", "audio/mpegurl", "audio/x-mpegurl", "audio/x-scpls"];
pub(super) const CAPTION_MIME_TYPES: &[&str] = &["text/vtt", "text/plain", "application/x-subrip"];

pub(super) fn source_mime_supported(mime: &str) -> bool {
    !SOURCE_MIME_EXCLUDED.contains(&mime)
        && (SOURCE_MIME_TYPES.contains(&mime) || SOURCE_MIME_PREFIXES.iter().any(|prefix| mime.starts_with(prefix)))
}

pub(super) const MIN_VIDEO_BITRATE: i64 = 32;
pub(super) const MAX_VIDEO_BITRATE: i64 = 20_000;
pub(super) const MIN_AUDIO_BITRATE: i64 = 32;
pub(super) const MAX_AUDIO_BITRATE: i64 = 512;
pub(super) const MIN_DIMENSION: i64 = 16;
pub(super) const MAX_DIMENSION: i64 = 4_320;

pub(super) const VIDEO_LIMIT: i64 = 10;
pub(super) const RENDITION_LIMIT: i64 = 15;
pub(super) const CAPTION_LIMIT: i64 = 30;
pub(super) const ENCODE_PERIOD_MS: i64 = 3_600_000;

pub(super) fn retention_ms(env: &worker::Env) -> i64 {
    env.var("_APP_MAINTENANCE_RETENTION_RENDITION")
        .ok()
        .and_then(|value| value.to_string().parse::<i64>().ok())
        .unwrap_or(43_200)
        * 1_000
}

pub(super) fn abuse_enabled(env: &worker::Env) -> bool {
    env.var("_APP_OPTIONS_ABUSE").ok().is_none_or(|value| value.to_string() != "disabled")
}
