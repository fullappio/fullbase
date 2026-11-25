use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{EVENT_PAYLOAD, Grant, KEY_ACTIVE, missing};
use crate::account::{input_with_limit, invalid_parameter, iso, sessions::private_json};

#[derive(Clone, Copy)]
pub(crate) enum Property {
    Name,
    Status,
    Labels,
    EmailVerification,
    PhoneVerification,
    Preferences,
    Impersonator,
}

impl Property {
    pub(super) fn lookup(method: &Method, path: &str) -> Option<Self> {
        Some(match (method, path) {
            (Method::Patch, "name") => Self::Name,
            (Method::Patch, "status") => Self::Status,
            (Method::Put, "labels") => Self::Labels,
            (Method::Patch, "verification") => Self::EmailVerification,
            (Method::Patch, "verification/phone") => Self::PhoneVerification,
            (Method::Patch, "prefs") => Self::Preferences,
            (Method::Patch, "impersonator") => Self::Impersonator,
            _ => return None,
        })
    }

    fn field(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Status => "status",
            Self::Labels => "labels",
            Self::EmailVerification => "emailVerification",
            Self::PhoneVerification => "phoneVerification",
            Self::Preferences => "prefs",
            Self::Impersonator => "impersonator",
        }
    }

    fn validate(self, value: Value) -> std::result::Result<Value, &'static str> {
        match self {
            Self::Name if value.as_str().is_some_and(|name| name.chars().count() <= 128 && !name.contains('\0')) => {
                Ok(value)
            }
            Self::Name => Err("Value must be at most 128 characters"),
            Self::Labels => {
                let Value::Array(labels) = value else {
                    return Err("Value must be an array of labels");
                };
                if labels.len() > 100
                    || labels.iter().any(|label| {
                        !label.as_str().is_some_and(|text| {
                            text.len() <= 36 && text.bytes().all(|byte| byte.is_ascii_alphanumeric())
                        })
                    })
                {
                    return Err("Value must contain at most 100 alphanumeric labels of up to 36 characters each");
                }
                let mut unique = BTreeSet::new();
                Ok(Value::Array(
                    labels
                        .into_iter()
                        .filter(|label| unique.insert(label.as_str().expect("validated label").to_owned()))
                        .collect(),
                ))
            }
            Self::Preferences => match value {
                Value::Object(_) if value.to_string().len() <= 65_535 => Ok(value),
                Value::Array(values) if values.is_empty() => Ok(Value::Object(Map::new())),
                _ => Err("Value must be a preferences object up to 65535 bytes"),
            },
            Self::Status | Self::Impersonator => match value {
                Value::Bool(_) => Ok(value),
                _ => Err("Value must be a valid boolean"),
            },
            Self::EmailVerification | Self::PhoneVerification => match value {
                Value::Bool(_) => Ok(value),
                Value::Number(number) if number.as_i64().is_some_and(|value| matches!(value, 0 | 1)) => {
                    Ok(Value::Bool(number.as_i64() == Some(1)))
                }
                Value::String(text) => match text.as_str() {
                    "true" | "1" => Ok(Value::Bool(true)),
                    "false" | "0" => Ok(Value::Bool(false)),
                    _ => Err("Value must be a valid boolean"),
                },
                _ => Err("Value must be a valid boolean"),
            },
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        db: &D1Database,
        grant: &Grant,
        id: &str,
    ) -> Result<Response> {
        let field = self.field();
        let limit = if matches!(self, Self::Preferences) { 66_560 } else { 16_384 };
        let mut body = match input_with_limit::<Map<String, Value>>(request, limit).await? {
            Ok(body) => body,
            Err(response) => return Ok(response),
        };
        let Some(value) = body.remove(field) else {
            return invalid_parameter(field, "Value is required");
        };
        let value = match self.validate(value) {
            Ok(value) => value,
            Err(error) => return invalid_parameter(field, error),
        };
        let stamp = iso(Date::now().as_millis() as i64)?;
        let path = format!("$.{field}");
        let data = value.to_string();
        let model = grant.read_model();
        let changed = db.prepare(format!(
            r#"WITH proposed AS MATERIALIZED (
                   SELECT json_set(account_profile, ?6, json(?7), '$."$updatedAt"', ?8) AS profile
                   FROM platform_users WHERE project_id = ?1 AND id = ?5 AND {KEY_ACTIVE}
               )
               UPDATE platform_users
               SET account_profile = proposed.profile,
                   enabled = coalesce(json_extract(proposed.profile, '$.status'), enabled),
                   prefs = coalesce(json_extract(proposed.profile, '$.prefs'), prefs),
                   minimum_factors = CASE WHEN json_extract(proposed.profile, '$.mfa') AND (
                       json_extract(proposed.profile, '$.emailVerification')
                       OR json_extract(proposed.profile, '$.phoneVerification')
                       OR EXISTS (SELECT 1 FROM platform_mfa WHERE project_id = ?1 AND user_id = ?5 AND totp_verified = 1)
                   ) THEN 2 ELSE 1 END
               FROM proposed WHERE project_id = ?1 AND id = ?5
               RETURNING {model} AS response"#,
        )).bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(id), &D1Type::Text(&path), &D1Type::Text(&data), &D1Type::Text(&stamp),
        ]))?;
        let (event, audit) = match self {
            Self::EmailVerification | Self::PhoneVerification => ("verification", "verification.update"),
            Self::Preferences => ("prefs", ""),
            _ => (field, "user.update"),
        };
        let log = db
            .prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', 'users.' || ?2 || '.update.' || ?3, ?4, 'user/' || ?2,
                    {EVENT_PAYLOAD}, ?5
             FROM platform_users WHERE project_id = ?1 AND id = ?2 AND changes() = 1",
        ))
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(id),
                &D1Type::Text(event),
                &D1Type::Text(audit),
                &D1Type::Text(&stamp),
            ])?;
        let results = db.batch(vec![changed, log]).await?;
        let [updated, _] = results.as_slice() else {
            return Err(worker::Error::RustError("unexpected Users update result count".into()));
        };
        #[derive(Deserialize)]
        struct Row {
            response: String,
        }
        let Some(row) = updated.results::<Row>()?.into_iter().next() else {
            return missing();
        };
        let model: Value = serde_json::from_str(&row.response)?;
        private_json(if matches!(self, Self::Preferences) { &model["prefs"] } else { &model }, 200)
    }
}
