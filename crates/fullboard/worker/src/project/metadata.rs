use std::collections::HashSet;

use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{COLUMNS, GRANTED, Grant, Project, model::Format, private_json};
use crate::{
    account::{input_named_fields, invalid_parameter, iso},
    http,
};

#[derive(Clone, Copy)]
pub enum Field {
    Labels,
    Preferences,
}

impl Field {
    pub(super) async fn update(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        format: Format,
    ) -> Result<Response> {
        let (name, audit, resource) = match self {
            Self::Labels => ("labels", "project.labels.update", format!("project.labels/{}", grant.project)),
            Self::Preferences => ("prefs", "project.prefs.update", format!("project/{}", grant.project)),
        };
        let mut input = match input_named_fields(request, &[name], 512 * 1024).await? {
            Ok(input) => input,
            Err(response) => return Ok(response),
        };
        let value = input.remove(name);
        let value = match self {
            Self::Labels => {
                let Some(labels) = labels(value) else {
                    return invalid_parameter("labels", LABELS_INVALID);
                };
                labels
            }
            Self::Preferences => match value {
                Some(Value::Object(prefs)) => Value::Object(prefs),
                Some(Value::Array(values)) if values.is_empty() => json!({}),
                None => return http::error(400, "general_argument_invalid", "Param \"prefs\" is not optional."),
                _ => return invalid_parameter("prefs", "Value must be a valid object."),
            },
        };
        let encoded = value.to_string();
        if matches!(self, Self::Preferences) && php_json_size(&encoded) > 65_535 {
            return invalid_parameter("prefs", "Value must be a valid object.");
        }
        let scopes = grant.scopes()?;
        let stamp = iso(Date::now().as_millis() as i64)?;
        let path = format!("$.{name}");
        let update = db
            .prepare(format!(
                r#"UPDATE platform_projects SET
                project_metadata=json_set(project_metadata,?4,json(?5),'$."$updatedAt"',?6)
                WHERE id=?1 AND {GRANTED} RETURNING {COLUMNS}"#
            ))
            .bind_refs([grant.project, grant.proof, &scopes, &path, &encoded, &stamp].map(D1Type::Text).iter())?;
        let audit = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
            SELECT ?1,?2,'',?3,?4,json_object('$id',?1),?5 WHERE changes()=1",
            )
            .bind_refs([grant.project, grant.actor, audit, &resource, &stamp].map(D1Type::Text).iter())?;
        let batch = db.batch(vec![update, audit]).await?;
        let result =
            batch.first().ok_or_else(|| worker::Error::RustError("missing project metadata mutation result".into()))?;
        let Some(project) = result.results::<Project>()?.into_iter().next() else {
            return grant.denied(db).await;
        };
        match self {
            Self::Labels => {
                project.response(env, db, grant, &serde_json::from_str(&project.auth_policy)?, format).await
            }
            Self::Preferences => private_json(&value),
        }
    }
}

impl Project {
    pub(super) fn preferences(&self) -> Result<Value> {
        let mut metadata: Map<String, Value> = serde_json::from_str(&self.project_metadata)?;
        Ok(metadata.remove("prefs").filter(Value::is_object).unwrap_or_else(|| json!({})))
    }
}

fn labels(value: Option<Value>) -> Option<Value> {
    let mut labels = match value {
        // An absent parameter defaults to an empty list; an explicit `null` is not a
        // valid ArrayList in the reference and must be rejected like any other type.
        None => Vec::new(),
        Some(Value::Array(labels)) if labels.len() <= 1_000 => labels,
        _ => return None,
    };
    if labels.iter().any(|label| {
        label.as_str().is_none_or(|label| {
            label.is_empty() || label.len() > 36 || !label.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    }) {
        return None;
    }
    let mut seen = HashSet::new();
    labels.retain(|label| seen.insert(label.clone()));
    Some(Value::Array(labels))
}

const LABELS_INVALID: &str = concat!(
    "Value must a valid array no longer than 1000 items and Value must be a valid string and at least 1 chars ",
    "and no longer than 36 chars and only consist of '0, 1, 2, 3, 4, 5, 6, 7, 8, 9, ",
    "A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z, ",
    "a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t, u, v, w, x, y, z' chars",
);

// The reference JSON encoder escapes slashes and uses UTF-16 escapes for non-ASCII characters.
fn php_json_size(encoded: &str) -> usize {
    encoded
        .chars()
        .map(|character| match character {
            '/' => 2,
            ascii if ascii.is_ascii() => 1,
            unicode => 6 * unicode.len_utf16(),
        })
        .sum()
}
