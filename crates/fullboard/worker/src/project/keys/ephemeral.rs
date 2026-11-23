use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, denied, digest, event, first, may_grant, missing, validated_scopes};
use crate::{
    account::{input_with_limit, invalid_parameter, iso},
    identifiers,
    jwt::Keys,
    project::{GRANTED, private_json},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Claims<'a> {
    purpose: &'static str,
    project_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_sequence: Option<&'a str>,
    scopes: &'a [Value],
    jti: &'a str,
    iat: u64,
    exp: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verified {
    purpose: String,
    project_id: String,
    project_sequence: Option<Value>,
    scopes: Vec<String>,
    iat: u64,
    exp: u64,
    nbf: Option<u64>,
    #[serde(default)]
    project_check_disabled: bool,
    #[serde(default)]
    runtime_ephemeral: bool,
}

pub(super) async fn issue(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    jwt: bool,
) -> Result<Response> {
    let body: Map<String, Value> = match input_with_limit(request, 256 * 1024).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let scopes = match validated_scopes(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(duration) = body.get("duration") else {
        return missing("duration");
    };
    let Some(duration) = duration.as_u64().filter(|value| (1..=3600).contains(value)) else {
        return invalid_parameter("duration", "Value must be a valid range between 1 and 3,600");
    };
    if jwt {
        return denied();
    }
    let now = Date::now().as_millis();
    let iat = now / 1_000;
    let exp = iat + duration;
    let id = identifiers::unique()?;
    let sequence = source_sequence(db, grant.project).await?;
    let token = Keys::current(env)?.encode(&Claims {
        purpose: "key",
        project_id: grant.project,
        project_sequence: sequence.as_deref(),
        scopes,
        jti: &id,
        iat,
        exp,
    })?;
    let secret = format!("ephemeral_{token}");
    let hash = digest(&secret);
    let scope_names = grant.scopes()?;
    let stamp = iso(now as i64)?;
    let expires_at = exp * 1000;
    let policy = json!({"scopes":scopes,"expires":expires_at,"sequence":sequence}).to_string();
    let boundary = may_grant("json_extract(?5,'$.scopes')", "json_extract(?5,'$.expires')");
    let insert = db
        .prepare(format!(
            r#"INSERT INTO platform_project_keys
        (project_id,secret_digest,scopes,expires_at_ms,ephemeral)
        SELECT id,?4,json_extract(?5,'$.scopes'),json_extract(?5,'$.expires'),1
        FROM platform_projects WHERE id=?1 AND {GRANTED} AND {boundary}
          AND json_extract(project_metadata,'$.sourceSequence') IS json_extract(?5,'$.sequence')
        RETURNING project_id"#
        ))
        .bind_refs([grant.project, grant.proof, &scope_names, &hash, &policy].map(D1Type::Text).iter())?;
    let results = db.batch(vec![insert, event(db, grant, &id, "create", &stamp, true)?]).await?;
    if first(&results)?.results::<Value>()?.is_empty() {
        return if grant.read(db).await?.is_some() { denied() } else { grant.denied(db).await };
    }
    Ok(private_json(&json!({"$id":id,"$createdAt":stamp,"$updatedAt":stamp,"name":"","description":"",
        "scopes":scopes,"sdks":[],"accessedAt":"","expire":iso(expires_at as i64)?,"secret":secret}))?
    .with_status(201))
}

pub(crate) async fn accept(env: &Env, db: &D1Database, project: &str, secret: &str, token: &str) -> Result<bool> {
    let Some(claims) =
        Keys::accepted(env).verify(token, 16_384).and_then(|claims| serde_json::from_slice::<Verified>(&claims).ok())
    else {
        return Ok(false);
    };
    let now = Date::now().as_millis() / 1_000;
    if claims.purpose != "key"
        || claims.project_id != project
        || claims.project_check_disabled
        || claims.runtime_ephemeral
        || claims.iat > now
        || claims.nbf.is_some_and(|time| time > now)
        || claims.exp <= now
        || claims.exp > claims.iat.saturating_add(86_400)
        || claims.scopes.len() > 250
    {
        return Ok(false);
    }
    let claimed_sequence = match claims.project_sequence {
        None | Some(Value::Null) => None,
        Some(Value::String(sequence)) => Some(sequence),
        Some(Value::Number(sequence)) if sequence.is_i64() || sequence.is_u64() => Some(sequence.to_string()),
        _ => return Ok(false),
    };
    let hash = digest(secret);
    let sequence = claimed_sequence.as_deref().unwrap_or_default();
    let cached = db
        .prepare(
            r#"SELECT EXISTS (
        SELECT 1 FROM platform_project_keys WHERE project_id=?1 AND secret_digest=?2 AND ephemeral=1
      ) AS present FROM platform_projects WHERE id=?1
      AND (?3='' OR json_extract(project_metadata,'$.sourceSequence')=?3)"#,
        )
        .bind_refs([project, &hash, sequence].map(D1Type::Text).iter())?
        .first::<u8>(Some("present"))
        .await?;
    match cached {
        None => return Ok(false),
        Some(1) => return Ok(true),
        Some(_) => (),
    }
    let scopes = serde_json::to_string(&claims.scopes)?;
    let expires = (claims.exp * 1000).to_string();
    db.prepare(
        r#"INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,ephemeral)
        SELECT id,?2,?3,CAST(?4 AS INTEGER),1 FROM platform_projects
         WHERE id=?1 AND (?5='' OR json_extract(project_metadata,'$.sourceSequence')=?5)
        ON CONFLICT(project_id,secret_digest) DO NOTHING"#,
    )
    .bind_refs([project, &hash, &scopes, &expires, sequence].map(D1Type::Text).iter())?
    .run()
    .await?;
    Ok(true)
}

async fn source_sequence(db: &D1Database, project: &str) -> Result<Option<String>> {
    db.prepare(
        "SELECT json_extract(project_metadata,'$.sourceSequence') AS sequence FROM platform_projects WHERE id=?1",
    )
    .bind_refs([&D1Type::Text(project)])?
    .first::<Option<String>>(Some("sequence"))
    .await
    .map(Option::flatten)
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?.prepare("DELETE FROM platform_project_keys WHERE rowid IN (
        SELECT rowid FROM platform_project_keys WHERE ephemeral=1 AND expires_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)
        ORDER BY expires_at_ms LIMIT 500
    )").run().await?;
    Ok(())
}
