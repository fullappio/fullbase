use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    auth_secrets,
    databases::valid_id,
    http, identifiers,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

use super::{
    MODEL, Mutation, RECENT, Stored, TTL, audit, challenge_response, first, invalid, missing, reauthenticate, settings,
    unsupported, webauthn,
};
use crate::account::{input, invalid_parameter, iso, sessions::private_json, tokens};

const CONFIGURATION: &str = "EXISTS (SELECT 1 FROM platform_projects p
    WHERE p.id=?1 AND p.auth_policy=?7 AND p.project_metadata=?8)";

#[derive(Deserialize)]
struct Registration {
    #[serde(rename = "passkeyId")]
    id: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Verify {
    credential: Value,
}

#[derive(Deserialize)]
struct Challenge {
    challenge: String,
    user_handle: String,
}

#[derive(Deserialize)]
struct UserHandle {
    user_handle: String,
}

pub(super) async fn start(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    now: u64,
) -> Result<Response> {
    let Some(settings) = settings(request, db, &user.project_id).await? else {
        return unsupported(false);
    };
    if !settings.enabled {
        return unsupported(true);
    }
    if !settings.configured() {
        return unsupported(false);
    }
    let input = match crate::account::input_fields(request, &["passkeyId", "name"]).await? {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    let options: Registration = match serde_json::from_value(Value::Object(input)) {
        Ok(options) => options,
        Err(_) => return invalid_parameter("passkeyId", "Passkey ID and name must be strings"),
    };
    let id = match options.id.as_deref().unwrap_or("unique()") {
        "unique()" => identifiers::unique()?,
        id if valid_id(id) => id.to_owned(),
        _ => return invalid_parameter("passkeyId", "Value is not a valid identifier"),
    };
    let name = options.name.as_deref().unwrap_or_default();
    if name.chars().count() > 128 {
        return invalid_parameter("name", "Value must be at most 128 characters");
    }
    let args = user.active_bindings(now);
    let existing = db
        .prepare(format!(
            "SELECT id,user_id,document FROM platform_passkeys WHERE project_id=?1 AND user_id=?2
         AND verified=1 AND EXISTS ({ACTIVE_ACCOUNT}) ORDER BY created_at_ms,id LIMIT 10",
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<Stored>()?;
    let mut exclude = Vec::new();
    let mut existing_handle = None;
    for row in existing {
        let (_, stored) = row.decoded(env, &user.project_id)?;
        let record = &stored["record"];
        let Some(descriptor) = webauthn::descriptor(record) else { return invalid() };
        if existing_handle.is_none() {
            existing_handle = webauthn::handle(record);
        }
        exclude.push(descriptor);
    }
    let user_handle = existing_handle.unwrap_or_else(|| webauthn::encode(utopia_auth::random_bytes(32)));
    let challenge = webauthn::encode(utopia_auth::random_bytes(32));
    let challenge_id = identifiers::unique()?;
    let stamp = iso(now as i64)?;
    let mut model = json!({
        "$id": id,"$createdAt": stamp,"$updatedAt": stamp,"type": "passkey",
        "userId": user.user_id,"verified":false,"name":name,"accessedAt":"",
    });
    let secret = auth_secrets::seal(
        env,
        &user.project_id,
        &user.user_id,
        "passkey",
        &id,
        &json!({"challengeId": challenge_id}).to_string(),
    )?;
    model["data"] = serde_json::from_str(&secret)?;
    let encoded_model = model.to_string();
    let upsert = db
        .prepare(format!(
        "INSERT INTO platform_passkeys(project_id,user_id,id,verified,created_at_ms,document,challenge_id,relying_party)
         SELECT ?1,?2,?9,0,?5,?10,?11,?12
         WHERE EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT} AND {CONFIGURATION}
           AND (SELECT count(*) FROM platform_passkeys WHERE project_id=?1 AND user_id=?2
                AND (verified=1 OR created_at_ms>=?5-300000) AND (id<>?9 OR verified=1))<10
         ON CONFLICT(project_id,id) DO UPDATE SET created_at_ms=excluded.created_at_ms,
              document=excluded.document,challenge_id=excluded.challenge_id,relying_party=excluded.relying_party
         WHERE platform_passkeys.user_id=?2 AND platform_passkeys.verified=0
         RETURNING id"
    ))
        .bind_refs(args.iter().chain([
            &D1Type::Text(&settings.policy),
            &D1Type::Text(&settings.metadata),
            &D1Type::Text(&id),
            &D1Type::Text(&encoded_model),
            &D1Type::Text(&challenge_id),
            &D1Type::Text(&settings.party.id),
        ]))?;
    let config = settings.party.fingerprint();
    // The options, the stored challenge and the verified record must carry one user handle. An abandoned
    // registration leaves its handle behind, so the row is replaced with the handle this ceremony hands out
    // instead of keeping a value the credential will not report back at sign-in.
    let persist_handle = db
        .prepare(
            "INSERT INTO platform_passkey_handles(project_id,user_id,handle)
         SELECT ?1,?2,?3 WHERE changes()=1
         ON CONFLICT(project_id,user_id) DO UPDATE SET handle=excluded.handle",
        )
        .bind_refs([user.project_id.as_str(), &user.user_id, &user_handle].map(D1Type::Text).iter())?;
    let issue = db
        .prepare(
            "INSERT INTO platform_passkey_challenges
            (project_id,id,user_id,session_id,passkey_id,configuration,challenge,user_handle,expires_at_ms)
         SELECT ?1,?2,?3,?4,?5,?6,?7,h.handle,?8
         FROM platform_passkey_handles h JOIN platform_passkeys k ON (k.project_id,k.user_id)=(h.project_id,h.user_id)
         WHERE h.project_id=?1 AND h.user_id=?3 AND k.id=?5 AND k.challenge_id=?2
         RETURNING user_handle",
        )
        .bind_refs([
            &D1Type::Text(&user.project_id),
            &D1Type::Text(&challenge_id),
            &D1Type::Text(&user.user_id),
            &D1Type::Text(&user.session_id),
            &D1Type::Text(&id),
            &D1Type::Text(&config),
            &D1Type::Text(&challenge),
            &D1Type::Real((now as i64 + TTL) as f64),
        ])?;
    let result = db.batch(vec![upsert, persist_handle, issue]).await?;
    if first::<Value>(&result)?.is_none() {
        let guard = db
            .prepare(format!("SELECT 1 AS present WHERE EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT} AND {CONFIGURATION}"))
            .bind_refs(args.iter().chain([&D1Type::Text(&settings.policy), &D1Type::Text(&settings.metadata)]))?
            .first::<u8>(Some("present"))
            .await?;
        if guard.is_none() {
            return reauthenticate();
        }
        let collision = db
            .prepare(
                "SELECT 1 AS present FROM platform_passkeys
             WHERE project_id=?1 AND id=?2 AND (verified=1 OR user_id<>?3)",
            )
            .bind_refs([user.project_id.as_str(), &id, &user.user_id].map(D1Type::Text).iter())?
            .first::<u8>(Some("present"))
            .await?;
        return if collision.is_some() {
            http::error(409, "user_passkey_already_exists", "A passkey with the requested ID already exists.")
        } else {
            http::error(
                400,
                "user_passkey_limit_exceeded",
                "The maximum number of passkeys for this user has been reached. Delete an existing passkey to add a new one.",
            )
        };
    }
    let user_handle = first::<UserHandle>(&result[2..])?
        .ok_or_else(|| worker::Error::RustError("passkey challenge was not saved".into()))?
        .user_handle;
    let profile: Value = serde_json::from_str(&user.account_profile)?;
    let username = ["email", "phone", "name"]
        .iter()
        .filter_map(|key| profile[key].as_str())
        .find(|text| !text.is_empty())
        .unwrap_or(&user.user_id);
    let display = profile["name"].as_str().filter(|text| !text.is_empty()).unwrap_or(username);
    challenge_response(
        &challenge_id,
        now as i64,
        &id,
        json!({
            "rp":{"id":settings.party.id,"name":settings.party.name},
            "user":{"id":user_handle,"name":username,"displayName":display},
            "challenge":challenge,"pubKeyCredParams":[{"type":"public-key","alg":-7},{"type":"public-key","alg":-257}],
            "authenticatorSelection":{"residentKey":"required","requireResidentKey":true,"userVerification":"required"},
            "attestation":"none","excludeCredentials":exclude,"timeout":TTL,
        }),
    )
}

pub(super) async fn verify(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    id: &str,
) -> Result<Response> {
    // Params are validated before the action reads the project's passkey policy.
    let mut input = match input::<Verify>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    input.credential = match super::assoc_credential(input.credential) {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let Some(settings) = settings(request, db, &user.project_id).await? else {
        return tokens::invalid_token();
    };
    if !settings.configured() {
        return tokens::invalid_token();
    }
    let args = user.active_bindings(Date::now().as_millis());
    let Some(row) = db
        .prepare(format!(
            "SELECT id,user_id,document FROM platform_passkeys
        WHERE project_id=?1 AND user_id=?2 AND id=?7 AND verified=0 AND EXISTS ({ACTIVE_ACCOUNT})"
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(id)]))?
        .first::<Stored>(None)
        .await?
    else {
        return missing();
    };
    let (mut model, data) = row.decoded(env, &user.project_id)?;
    let challenge_id = data["challengeId"].as_str().unwrap_or_default();
    let config = settings.party.fingerprint();
    let Some(challenge) = db.prepare(format!(
        "DELETE FROM platform_passkey_challenges WHERE project_id=?1 AND user_id=?2 AND session_id=?3
          AND expires_at_ms>=?5 AND {CONFIGURATION} AND passkey_id=?9 AND id=?10 AND configuration=?11
          AND EXISTS (SELECT 1 FROM platform_passkeys WHERE project_id=?1 AND user_id=?2 AND id=?9 AND verified=0 AND challenge_id=?10)
          AND EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT} RETURNING challenge,user_handle",
    )).bind_refs(args.iter().chain([
        &D1Type::Text(&settings.policy),&D1Type::Text(&settings.metadata),&D1Type::Text(id),
        &D1Type::Text(challenge_id),&D1Type::Text(&config),
    ]))?.first::<Challenge>(None).await? else {
        return tokens::invalid_token();
    };
    let Some(record) =
        webauthn::registration(&settings.party, &challenge.challenge, &challenge.user_handle, &input.credential).await
    else {
        return invalid();
    };
    let Some(raw) = webauthn::raw_id(&input.credential) else { return invalid() };
    let digest = webauthn::digest(&raw);
    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    model["$updatedAt"] = json!(stamp);
    model["verified"] = json!(true);
    let document = row.seal(env, &user.project_id, model, &json!({"record":record}))?;
    let update = db
        .prepare(format!(
            "UPDATE OR IGNORE platform_passkeys SET verified=1,document=?11,credential_digest=?12,challenge_id=NULL
         WHERE project_id=?1 AND user_id=?2 AND id=?9 AND verified=0 AND challenge_id=?10
           AND {CONFIGURATION} AND EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT}
         RETURNING {MODEL} AS response"
        ))
        .bind_refs(user.active_bindings(now).iter().chain([
            &D1Type::Text(&settings.policy),
            &D1Type::Text(&settings.metadata),
            &D1Type::Text(id),
            &D1Type::Text(challenge_id),
            &D1Type::Text(&document),
            &D1Type::Text(&digest),
        ]))?;
    let audit = audit(db, &user.project_id, &user.user_id, id, "passkey.create", &stamp)?;
    let result = db.batch(vec![update, audit]).await?;
    if let Some(row) = first::<Mutation>(&result)? {
        return private_json(&serde_json::from_str::<Value>(&row.response)?, 200);
    }
    if db
        .prepare("SELECT 1 AS present FROM platform_passkeys WHERE project_id=?1 AND credential_digest=?2")
        .bind_refs([user.project_id.as_str(), &digest].map(D1Type::Text).iter())?
        .first::<u8>(Some("present"))
        .await?
        .is_some()
    {
        return http::error(409, "user_passkey_already_exists", "This passkey is already registered in the project.");
    }
    missing()
}
