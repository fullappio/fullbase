use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{
    account::{oauth2::oidc, tokens},
    auth_secrets, identifiers,
    jwt::Keys,
    session,
};

use super::{Grant, NewSession, OPEN_PROJECT, devices, inserted};
use crate::account::abuse::Reservation;

const MAX_AGE_SECONDS: i64 = 60;
const CLOCK_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const MARKER: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";

pub(super) struct Proof {
    id: String,
    digest: String,
    wrapped: String,
    created_at_ms: i64,
    expires_at_ms: i64,
}

impl Proof {
    pub fn issue(env: &Env, provider: &str, now: i64) -> Result<Self> {
        let raw = identifiers::random_hex::<32>()?;
        let id = identifiers::unique()?;
        let issued = now / 1000;
        let expiry = issued + MAX_AGE_SECONDS;
        let wrapped =
            Keys::current(env)?.encode(&json!({"secret":raw, "provider":provider, "iat":issued, "exp":expiry}))?;
        Ok(Self { id, digest: session::digest(&raw), wrapped, created_at_ms: now, expires_at_ms: expiry * 1000 })
    }

    pub fn prepare(
        &self,
        db: &D1Database,
        args: &[D1Type<'_>],
        subject: &str,
        stamp: &str,
        statements: &mut Vec<D1PreparedStatement>,
    ) -> Result<()> {
        statements.push(db.prepare(format!(
            "INSERT INTO platform_oauth2_login_proofs(project_id,user_id,id,provider,provider_uid,proof_digest,created_at_ms,expires_at_ms)
             SELECT ?1,?2,?4,json_extract(?5,'$.provider'),json_extract(?5,'$.subject'),?6,?7,?8
             WHERE EXISTS ({MARKER})"
        )).bind_refs(args.iter().chain([
            &D1Type::Text(&self.id), &D1Type::Text(subject),
            &D1Type::Text(&self.digest), &D1Type::Real(self.created_at_ms as f64), &D1Type::Real(self.expires_at_ms as f64),
        ]))?);
        statements.push(
            db.prepare(format!(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'users.'||?2||'.tokens.'||?4||'.create','token.create','user/'||?2,json_object('userId',?2),?5
             WHERE EXISTS ({MARKER})"
            ))
            .bind_refs(args.iter().chain([&D1Type::Text(&self.id), &D1Type::Text(stamp)]))?,
        );
        Ok(())
    }

    pub fn response(&self, user: &str) -> Result<Response> {
        super::sessions::private_json(&json!({"userId":user,"secret":self.wrapped}), 201)
    }
}

#[derive(Deserialize)]
pub(super) struct Secret {
    provider: String,
    secret: String,
    iat: i64,
    exp: Option<i64>,
}

impl Secret {
    pub fn open(env: &Env, wrapped: &str, now: i64) -> Option<Self> {
        if wrapped.as_bytes().iter().filter(|byte| **byte == b'.').count() != 2 {
            return None;
        }
        let claims = Keys::accepted(env).verify(wrapped, 512)?;
        let token: Self = serde_json::from_slice(&claims).ok()?;
        let now = now / 1000;
        let expires_at = token.iat.checked_add(MAX_AGE_SECONDS)?.min(token.exp.unwrap_or(i64::MAX));
        (token.iat <= now
            && now < expires_at
            && !token.provider.is_empty()
            && token.secret.len() == 64
            && token.secret.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(token)
    }
}

#[derive(Deserialize)]
struct Stored {
    id: String,
    identity_id: String,
    provider_uid: String,
    identity_response: String,
    credentials: Option<String>,
    account_profile: String,
}

pub(super) async fn redeem(
    request: &Request,
    env: &Env,
    db: &D1Database,
    mut grant: Grant,
    user: &str,
    secret: Secret,
    reservation: &Reservation,
) -> Result<Response> {
    let digest = session::digest(&secret.secret);
    let record = db
        .prepare(format!(
            "SELECT t.id,i.id AS identity_id,i.provider_uid,i.response AS identity_response,i.credentials,u.account_profile
             FROM platform_oauth2_login_proofs t
             JOIN platform_users u ON (u.project_id,u.id)=(t.project_id,t.user_id)
             JOIN platform_identities i ON (i.project_id,i.user_id,i.provider)=(t.project_id,t.user_id,?4)
             WHERE t.project_id=?1 AND t.user_id=?2 AND t.proof_digest=?3
               AND (t.provider IS NULL OR (t.provider,t.provider_uid)=(i.provider,i.provider_uid))
               AND t.consumed_at_ms IS NULL AND t.expires_at_ms>{CLOCK_MS}
               AND u.enabled=1 AND u.password_reset_required=0
             ORDER BY coalesce(i.source_sequence,i.rowid),i.id LIMIT 1"
        ))
        .bind_refs([grant.project.as_str(), user, &digest, &secret.provider].map(D1Type::Text).iter())?
        .first::<Stored>(None)
        .await?;
    let Some(record) = record else { return tokens::invalid_token() };

    let profile: Value = serde_json::from_str(&record.account_profile)?;
    let identity_response: Value = serde_json::from_str(&record.identity_response)?;
    let credentials: Value = if let Some(sealed) = &record.credentials {
        serde_json::from_str(&auth_secrets::open(env, &grant.project, user, "identity", &record.identity_id, sealed)?)?
    } else {
        json!({})
    };
    grant.now = Date::now().as_millis() as i64;
    let mut session = NewSession::with_provider(
        request,
        &grant,
        user,
        (&secret.provider, "email"),
        Some(&record.provider_uid),
        grant.policy.duration(),
        false,
    )?;
    session.model["factors"] = json!(["email", "oauth2"]);
    session.model["providerAccessTokenExpiry"] =
        json!(identity_response["providerAccessTokenExpiry"].as_str().unwrap_or_default());
    let access = credentials["providerAccessToken"].as_str().unwrap_or_default();
    let refresh = credentials["providerRefreshToken"].as_str().unwrap_or_default();
    let mut session_credentials = json!({"providerAccessToken":access,"providerRefreshToken":refresh});
    if let Some(binding) = credentials.get(oidc::CREDENTIALS_FIELD) {
        session_credentials[oidc::CREDENTIALS_FIELD] = binding.clone();
    }
    let sealed = auth_secrets::seal(
        env,
        &grant.project,
        user,
        "session-provider",
        &session.id,
        &session_credentials.to_string(),
    )?;
    let device = devices::login_guard(15);
    let update = db
        .prepare(format!(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,
              native_session,device_id,provider_credentials)
         SELECT p.id,u.id,?6,?7,?4,?8,2,?9,1,?15,?10
         FROM platform_projects p JOIN platform_users u ON u.project_id=p.id
         JOIN platform_oauth2_login_proofs t ON (t.project_id,t.user_id)=(u.project_id,u.id)
         JOIN platform_identities i ON (i.project_id,i.user_id,i.provider)=(t.project_id,t.user_id,?18)
         WHERE {OPEN_PROJECT} AND {device} AND u.id=?5 AND u.enabled=1 AND u.password_reset_required=0
           AND (p.sessions_invalidated_at_ms IS NULL OR p.sessions_invalidated_at_ms<t.created_at_ms)
           AND t.id=?11 AND t.proof_digest=?12 AND t.consumed_at_ms IS NULL AND t.expires_at_ms>{CLOCK_MS}
           AND (t.provider IS NULL OR (t.provider,t.provider_uid)=(i.provider,i.provider_uid))
           AND i.id=?13 AND i.credentials IS ?14 AND i.response=?17
         RETURNING id",
    ))
        .bind_refs(
            grant
                .bindings()
                .iter()
                .chain([
                    &D1Type::Text(user),
                    &D1Type::Text(&session.id),
                    &D1Type::Text(&session.digest),
                    &D1Type::Real(session.expiry as f64),
                    &D1Type::Text(&session.model.to_string()),
                    &D1Type::Text(&sealed),
                    &D1Type::Text(&record.id),
                    &D1Type::Text(&digest),
                    &D1Type::Text(&record.identity_id),
                    &record.credentials.as_deref().map_or(D1Type::Null, D1Type::Text),
                ])
                .chain(devices::login_bindings(grant.device.as_ref()).iter())
                .chain([&D1Type::Text(&record.identity_response), &D1Type::Text(&secret.provider)]),
        )?;
    let consume = db
        .prepare(format!(
            "UPDATE platform_oauth2_login_proofs SET consumed_at_ms={CLOCK_MS} WHERE (project_id,user_id,id)=(?1,?2,?3)
             AND EXISTS (SELECT 1 FROM platform_sessions WHERE (project_id,user_id,id)=(?1,?2,?4))",
        ))
        .bind_refs([grant.project.as_str(), user, &record.id, &session.id].map(D1Type::Text).iter())?;
    let release = reservation.release_with_session(db, user, &session.id)?;
    let mut statements = vec![update, consume, release];
    let attachment = session.attach(db, &grant, &mut statements)?;
    let result = db.batch(statements).await?;
    if !inserted(&result)? {
        return tokens::invalid_token();
    }
    session.model["providerAccessToken"] = json!(access);
    session.model["providerRefreshToken"] = json!(refresh);
    session.response_with_secret(
        request,
        env,
        &grant,
        profile["name"].as_str().unwrap_or_default(),
        attachment,
        &result,
        // Session.php marks `secret` sensitive: only an API key caller sees it.
        grant.key.is_some(),
    )
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(format!("DELETE FROM platform_oauth2_login_proofs WHERE expires_at_ms<={CLOCK_MS}"))
        .run()
        .await?;
    Ok(())
}
