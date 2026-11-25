use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Method, Request, Response, Result, d1::D1Type};

use super::{php_query, require_console};
use crate::{
    access::{Access, Scope},
    account::{
        abuse::{Kind, Reservation},
        invalid_parameter,
    },
    http,
    jwt::Keys,
};

const PATH: &str = "/v1/console/alerts/unsubscribe";
const PURPOSE: &str = "alerts_unsubscribe";
const SCOPE_MONITOR: &str = "monitor";
const SCOPE_ALL: &str = "all";

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Get,
    Create,
    Delete,
}

impl Route {
    pub(crate) fn lookup(method: &Method, path: &str) -> Option<Self> {
        if path != PATH {
            return None;
        }
        match method {
            Method::Get => Some(Self::Get),
            Method::Post => Some(Self::Create),
            Method::Delete => Some(Self::Delete),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        if let Access::Denied(denial) = require_console(request, env, Scope::Public).await? {
            return denial.response();
        }
        let db = env.d1("PLATFORM")?;
        let now = Date::now().as_millis() as i64;
        let ip = client_ip(request);
        // The reference limits this public route to 60 attempts a minute per IP and URL;
        // Graphql is the existing 60-a-minute bucket, keyed by the route name.
        let limit = match Reservation::acquire(
            env,
            &db,
            "console",
            &ip,
            Kind::Graphql("console-alerts-unsubscribe"),
            false,
            now,
        )
        .await?
        {
            Ok(limit) => limit,
            Err(response) => return Ok(response),
        };

        let fields = if request.method() == Method::Get { Map::new() } else { body(request).await? };
        for (name, description) in [
            ("token", "Value must be a valid string and no longer than 2048 chars"),
            ("scope", "Value must be one of (monitor, all)"),
        ] {
            if fields.get(name).is_some_and(|value| !value.is_null() && !value.is_string()) {
                return invalid_parameter(name, description);
            }
        }
        let field = |name: &str| match fields.get(name) {
            Some(Value::String(value)) => Some(value.clone()),
            Some(Value::Null) | None => None,
            Some(_) => None,
        };
        let query = query_value(request, "token")?;
        let token = field("token").filter(|token| !token.is_empty()).or(query).unwrap_or_default();
        if token.chars().count() > 2048 {
            return invalid_parameter("token", "Value must be a valid string and no longer than 2048 chars");
        }
        // The reference reads `scope` from the payload on POST/DELETE and from the
        // query only on GET; the token is the one field with a query fallback.
        let query_scope = if request.method() == Method::Get { query_value(request, "scope")? } else { None };
        let scope = field("scope").or(query_scope).unwrap_or_else(|| SCOPE_MONITOR.to_owned());
        if !matches!(scope.as_str(), SCOPE_MONITOR | SCOPE_ALL) {
            return invalid_parameter("scope", "Value must be one of (monitor, all)");
        }

        let claims = match verify(env, &token, now / 1000) {
            Some(claims) => claims,
            None => return invalid_token(),
        };
        let Some(alerts) = db
            .prepare("SELECT alerts_unsubscribed FROM platform_users WHERE project_id='console' AND id=?1")
            .bind_refs([&D1Type::Text(&claims.user_id)])?
            .first::<String>(Some("alerts_unsubscribed"))
            .await?
        else {
            return invalid_token();
        };
        let monitor = monitor(&db, &claims.monitor_id).await?;
        let kind = monitor.as_ref().map_or_else(|| claims.kind.clone(), |monitor| monitor.kind.clone());
        let unsubscribed: Vec<String> = serde_json::from_str(&alerts).unwrap_or_default();
        let opted_out = unsubscribed.iter().any(|entry| entry == &claims.monitor_id);
        let type_entry = format!("type:{kind}");
        let type_opted_out = unsubscribed.iter().any(|entry| entry == &type_entry);
        let opt_out = allows_type_opt_out(&kind);

        if matches!(self, Self::Get) {
            let project = match monitor.as_ref().filter(|monitor| !monitor.project_id.is_empty()) {
                Some(monitor) => db
                    .prepare("SELECT coalesce(display_name,'') AS name FROM platform_projects WHERE id=?1")
                    .bind_refs([&D1Type::Text(&monitor.project_id)])?
                    .first::<String>(Some("name"))
                    .await?
                    .unwrap_or_default(),
                None => String::new(),
            };
            let mut response = http::json_response(&json!({
                "monitorName":monitor.as_ref().map_or("", |monitor| monitor.name.as_str()),
                "projectName":project,
                "type":kind,
                "optOut":opt_out,
                "monitor":opted_out,
                "all":type_opted_out,
            }))?;
            response.headers_mut().set("Cache-Control", "private, no-store")?;
            limit.headers(&mut response)?;
            return Ok(response);
        }

        let entry = if scope == SCOPE_ALL {
            if !opt_out {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "This monitor's type does not allow stopping all of its emails.",
                );
            }
            type_entry
        } else {
            claims.monitor_id
        };
        let changed = match self {
            Self::Create => {
                db.prepare(
                    "UPDATE platform_users
                     SET alerts_unsubscribed = CASE
                         WHEN EXISTS (SELECT 1 FROM json_each(alerts_unsubscribed) WHERE value=?2)
                         THEN alerts_unsubscribed
                         ELSE json_insert(alerts_unsubscribed, '$[#]', ?2)
                     END
                     WHERE project_id='console' AND id=?1
                     RETURNING alerts_unsubscribed",
                )
                .bind_refs([&D1Type::Text(&claims.user_id), &D1Type::Text(&entry)])?
                .first::<String>(Some("alerts_unsubscribed"))
                .await?
            }
            Self::Delete => {
                db.prepare(
                    "UPDATE platform_users
                     SET alerts_unsubscribed = CASE
                         WHEN EXISTS (SELECT 1 FROM json_each(alerts_unsubscribed) WHERE value=?2)
                         THEN (SELECT json_group_array(value) FROM json_each(alerts_unsubscribed) WHERE value<>?2)
                         ELSE alerts_unsubscribed
                     END
                     WHERE project_id='console' AND id=?1
                     RETURNING alerts_unsubscribed",
                )
                .bind_refs([&D1Type::Text(&claims.user_id), &D1Type::Text(&entry)])?
                .first::<String>(Some("alerts_unsubscribed"))
                .await?
            }
            Self::Get => unreachable!(),
        };
        if changed.is_none() {
            return invalid_token();
        }
        let mut response = Response::empty()?.with_status(204);
        limit.headers(&mut response)?;
        Ok(response)
    }
}

struct Claims {
    user_id: String,
    monitor_id: String,
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawClaims {
    user_id: Option<String>,
    monitor_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    purpose: Option<String>,
    exp: Option<i64>,
    nbf: Option<i64>,
}

fn verify(env: &Env, token: &str, now: i64) -> Option<Claims> {
    let payload = Keys::accepted(env).verify(token, 2048)?;
    let claims: RawClaims = serde_json::from_slice(&payload).ok()?;
    if claims.purpose.as_deref() != Some(PURPOSE)
        || claims.nbf.is_some_and(|start| now < start)
        || claims.exp.is_none_or(|end| now >= end)
    {
        return None;
    }
    let user_id = claims.user_id.filter(|value| !value.is_empty())?;
    let monitor_id = claims.monitor_id.filter(|value| !value.is_empty())?;
    let kind = claims.kind.filter(|value| !value.is_empty())?;
    Some(Claims { user_id, monitor_id, kind })
}

/// The monitor the token names, or none once it was deleted. The token keeps
/// the type so a deleted monitor's link still reaches its type-wide opt-out.
#[derive(Deserialize)]
struct Monitor {
    name: String,
    project_id: String,
    #[serde(rename = "type")]
    kind: String,
}

async fn monitor(db: &worker::d1::D1Database, id: &str) -> Result<Option<Monitor>> {
    // The alerts migration may not be applied on an installation that has not
    // enabled monitors; the link still works, it just has no name to show.
    let present = db
        .prepare(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='platform_monitors') AS present",
        )
        .first::<u8>(Some("present"))
        .await?
        .unwrap_or(0);
    if present == 0 {
        return Ok(None);
    }
    db.prepare("SELECT name, project_id, type FROM platform_monitors WHERE id=?1 LIMIT 1")
        .bind_refs([&D1Type::Text(id)])?
        .first(None)
        .await
}

/// The alert types an installation ships; only these can stop every email of
/// their type at once (`app/config/alerts.php`).
fn allows_type_opt_out(kind: &str) -> bool {
    kind == "usage"
}

async fn body(request: &mut Request) -> Result<Map<String, Value>> {
    if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        return Ok(Map::new());
    }
    let content_type = request.headers().get("Content-Type")?.unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if media == "application/json" {
        return Ok(match request.json::<Value>().await {
            Ok(Value::Object(fields)) => fields,
            _ => Map::new(),
        });
    }
    if media == "application/x-www-form-urlencoded" {
        let data = request.text().await?;
        return Ok(form_fields(&data));
    }
    Ok(Map::new())
}

fn form_fields(data: &str) -> Map<String, Value> {
    let mut fields = Map::new();
    for pair in data.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let decode = |value: &str| {
            percent_encoding::percent_decode_str(&value.replace('+', " ")).decode_utf8_lossy().into_owned()
        };
        fields.insert(decode(name), Value::String(decode(value)));
    }
    fields
}

fn query_value(request: &Request, name: &str) -> Result<Option<String>> {
    Ok(php_query(request.url()?.query()).into_iter().filter(|(key, _)| key == name).next_back().map(|(_, value)| value))
}

fn client_ip(request: &Request) -> String {
    request
        .headers()
        .get("CF-Connecting-IP")
        .ok()
        .flatten()
        .filter(|ip| ip.parse::<std::net::IpAddr>().is_ok())
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

fn invalid_token() -> Result<Response> {
    http::error(401, "user_invalid_token", "Invalid token passed in the request.")
}

#[cfg(test)]
mod tests {
    use super::{allows_type_opt_out, form_fields};

    #[test]
    fn only_usage_allows_type_wide_opt_out() {
        assert!(allows_type_opt_out("usage"));
        assert!(!allows_type_opt_out(""));
        assert!(!allows_type_opt_out("other"));
    }

    #[test]
    fn form_fields_decode_php_style() {
        let fields = form_fields("token=abc%2Bdef&scope=all");
        assert_eq!(fields.get("token").and_then(|value| value.as_str()), Some("abc+def"));
        assert_eq!(fields.get("scope").and_then(|value| value.as_str()), Some("all"));
    }
}
