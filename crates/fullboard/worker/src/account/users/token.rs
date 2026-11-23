use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, KEY_ACTIVE, missing, private_json};
use crate::{
    account::{input_fields, invalid_parameter, iso, tokens},
    auth_secrets, identifiers,
};

pub(super) async fn create(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    user: &str,
) -> Result<Response> {
    let mut options = match input_fields(request, &["length", "expire"]).await? {
        Ok(options) => options,
        Err(response) => return Ok(response),
    };
    let Some(length) = range(options.remove("length"), 6, 4..=128) else {
        return invalid_parameter("length", "Value must be a valid range between 4 and 128");
    };
    let Some(ttl) = range(options.remove("expire"), 900, 60..=31_536_000) else {
        return invalid_parameter("expire", "Value must be a valid range between 60 and 31,536,000");
    };
    let now = Date::now().as_millis() as i64;
    let expires = now + ttl * 1000;
    let created_at = iso(now)?;
    let id = identifiers::unique()?;
    let secret = identifiers::random_hex::<64>()?;
    let secret = &secret[..length as usize];
    let version = tokens::key_version(env, "_APP_OPENSSL_KEY_CURRENT");
    let proof = tokens::fingerprint(
        &auth_secrets::instance_key(env, version)?,
        version,
        &grant.project,
        user,
        "generic",
        secret,
    );
    let mut model = tokens::model(&id, user, &created_at, &iso(expires)?, "");
    let record = model.to_string();
    let mut bindings = grant.bindings();
    bindings[3] = D1Type::Real(now as f64);
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,expires_at_ms,response)
         SELECT ?1,u.id,?6,'generic',?7,?8,?9
         FROM platform_users u WHERE u.project_id=?1 AND u.id=?5 AND {KEY_ACTIVE}
         RETURNING id",
        ))
        .bind_refs(bindings.iter().chain([
            &D1Type::Text(user),
            &D1Type::Text(&id),
            &D1Type::Text(&proof),
            &D1Type::Real(expires as f64),
            &D1Type::Text(&record),
        ]))?;
    let audit = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,'','users.'||user_id||'.tokens.'||id||'.create','tokens.create',
                'user/'||user_id,response,?4
         FROM platform_account_tokens WHERE (project_id,user_id,id)=(?1,?2,?3)",
        )
        .bind_refs([grant.project.as_str(), user, &id, &created_at].map(D1Type::Text).iter())?;
    let rows = db.batch(vec![insert, audit]).await?;
    let row = rows.first().ok_or_else(|| worker::Error::RustError("missing Users token mutation result".into()))?;
    if row.results::<Value>()?.is_empty() {
        return missing();
    }
    if grant.show_credentials {
        model["secret"] = json!(secret);
    }
    private_json(&model, 201)
}

fn range(value: Option<Value>, default: i64, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
    let value = match value {
        None | Some(Value::Null) => default,
        Some(Value::Number(number)) => number.as_i64()?,
        Some(Value::String(text)) => text.trim().parse().ok()?,
        _ => return None,
    };
    range.contains(&value).then_some(value)
}
