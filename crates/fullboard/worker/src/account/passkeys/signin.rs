use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{access::Denial, identifiers, session};

use super::{Stored, TTL, challenge_response, first, invalid, settings, unsupported, webauthn};
use crate::account::{input, invalid_parameter, iso, sessions::private_json, tokens};

const SIGN_IN: &str = "EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=?1 AND p.auth_policy=?2
    AND p.project_metadata=?3
    AND ((?4 IS NULL AND p.rest_enabled=1 AND p.account_enabled=1) OR EXISTS (
        SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
        WHERE k.project_id=p.id AND k.secret_digest=?4 AND s.value='sessions.write'
         AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
    )))";

pub(super) async fn challenge(
    request: &Request,
    db: &D1Database,
    project: &str,
    key: Option<&str>,
    now: i64,
) -> Result<Response> {
    let Some(settings) = settings(request, db, project).await? else {
        return unsupported(false);
    };
    if !settings.enabled && key.is_none() {
        return unsupported(true);
    }
    if !settings.configured() {
        return unsupported(false);
    }
    let challenge = webauthn::encode(utopia_auth::random_bytes(32));
    let id = identifiers::unique()?;
    let config = settings.party.fingerprint();
    let saved = db
        .prepare(format!(
            "INSERT INTO platform_passkey_challenges(project_id,id,configuration,challenge,expires_at_ms)
         SELECT ?1,?5,?6,?7,?8 WHERE {SIGN_IN} RETURNING id",
        ))
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(&settings.policy),
            &D1Type::Text(&settings.metadata),
            &key.map_or(D1Type::Null, D1Type::Text),
            &D1Type::Text(&id),
            &D1Type::Text(&config),
            &D1Type::Text(&challenge),
            &D1Type::Real((now + TTL) as f64),
        ])?
        .first::<String>(Some("id"))
        .await?;
    if saved.is_none() {
        return Denial::Unauthorized.response();
    }
    challenge_response(
        &id,
        now,
        "",
        json!({
            "challenge":challenge,"rpId":settings.party.id,"allowCredentials":[],"userVerification":"required","timeout":TTL,
        }),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assertion {
    challenge_id: String,
    credential: Value,
}

pub(super) async fn authenticate(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    key: Option<&str>,
) -> Result<Response> {
    let mut input = match input::<Assertion>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if !crate::databases::valid_id(&input.challenge_id) {
        return invalid_parameter("challengeId", "Value is not a valid identifier");
    }
    input.credential = match super::assoc_credential(input.credential) {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let Some(settings) = settings(request, db, project).await? else {
        return tokens::invalid_token();
    };
    if !settings.configured() {
        return tokens::invalid_token();
    }
    let config = settings.party.fingerprint();
    let bindings = [
        D1Type::Text(project),
        D1Type::Text(&settings.policy),
        D1Type::Text(&settings.metadata),
        key.map_or(D1Type::Null, D1Type::Text),
    ];
    let Some(challenge) = db
        .prepare(format!(
            "DELETE FROM platform_passkey_challenges WHERE project_id=?1 AND user_id IS NULL AND id=?5
         AND configuration=?6 AND expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER) AND {SIGN_IN}
         RETURNING challenge",
        ))
        .bind_refs(bindings.iter().chain([&D1Type::Text(&input.challenge_id), &D1Type::Text(&config)]))?
        .first::<String>(Some("challenge"))
        .await?
    else {
        return tokens::invalid_token();
    };
    let Some(id) = webauthn::raw_id(&input.credential) else {
        return invalid();
    };
    let digest = webauthn::digest(&id);
    for _ in 0..3 {
        let Some(row) = db
            .prepare(
                "SELECT id,user_id,document FROM platform_passkeys WHERE project_id=?1
             AND credential_digest=?2 AND verified=1 AND (relying_party IS NULL OR relying_party=?3)",
            )
            .bind_refs([project, &digest, &settings.party.id].map(D1Type::Text).iter())?
            .first::<Stored>(None)
            .await?
        else {
            return invalid();
        };
        let (mut model, mut data) = row.decoded(env, project)?;
        let Some(verified) =
            webauthn::authenticate(&settings.party, &challenge, &input.credential, &data["record"]).await
        else {
            return invalid();
        };
        let now = Date::now().as_millis() as i64;
        let stamp = iso(now)?;
        let id = identifiers::unique()?;
        let secret = identifiers::random_hex::<128>()?;
        let secret_digest = session::digest(&secret);
        data["record"] = verified;
        model["accessedAt"] = json!(stamp);
        model["$updatedAt"] = json!(stamp);
        let updated = row.seal(env, project, model, &data)?;
        let expiry = now + 60_000;
        let update = db
            .prepare(format!(
                "UPDATE platform_passkeys SET document=?9 WHERE project_id=?1 AND id=?5 AND user_id=?6
             AND document=?7 AND credential_digest=?8 AND verified=1 AND {SIGN_IN}
             RETURNING id",
            ))
            .bind_refs(bindings.iter().chain([
                &D1Type::Text(&row.id),
                &D1Type::Text(&row.user_id),
                &D1Type::Text(&row.document),
                &D1Type::Text(&digest),
                &D1Type::Text(&updated),
            ]))?;
        let issue = db
            .prepare(
                "INSERT INTO platform_passkey_tokens(project_id,user_id,id,proof_digest,expires_at_ms)
             SELECT ?1,?2,?3,?4,?5 WHERE changes()=1 AND EXISTS (
               SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND enabled=1
             ) RETURNING id",
            )
            .bind_refs([
                &D1Type::Text(project),
                &D1Type::Text(&row.user_id),
                &D1Type::Text(&id),
                &D1Type::Text(&secret_digest),
                &D1Type::Real(expiry as f64),
            ])?;
        let audit = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'','passkey.token.create','user/'||?2,json_object('$id',?3,'userId',?2),?4 WHERE changes()=1",
            )
            .bind_refs([project, &row.user_id, &id, &stamp].map(D1Type::Text).iter())?;
        let result = db.batch(vec![update, issue, audit]).await?;
        if first::<Value>(&result)?.is_none() {
            continue;
        }
        if first::<Value>(&result[1..])?.is_none() {
            return Denial::Blocked.response();
        }
        let mut response = tokens::model(&id, &row.user_id, &stamp, &iso(expiry)?, "");
        response["secret"] = json!(secret);
        return private_json(&response, 201);
    }
    invalid()
}
