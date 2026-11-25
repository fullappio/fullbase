mod adapter;

use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{
    account::oauth2::oidc,
    auth_secrets, http, identifiers,
    project::OAuthSnapshot,
    session::{ACTIVE_ACCOUNT, SessionUser, digest},
};

use super::{PROVIDER_PURPOSE, RenewalSnapshot, SESSION_TARGET, iso, missing};

const LEASE_MS: f64 = 30_000.0;
const CLOCK_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";

pub(super) struct Refresh {
    pub config: OAuthSnapshot,
    adapter: adapter::Adapter,
    /// SHA-256 of the lease token handed out by [`Refresh::reserve`]. The raw
    /// token never reaches D1, so a database snapshot cannot be replayed as an
    /// active lease. It is compared like the session secret digest.
    lease: String,
}

pub(super) struct Applied<'a> {
    pub lease: &'a Refresh,
    pub sealed: String,
    pub expiry: String,
    pub photo: Option<String>,
    access: String,
    id_token: Option<String>,
}

impl Applied<'_> {
    pub async fn sync_photo(&self, db: &D1Database, user: &SessionUser, id: &str) -> Result<()> {
        if self.photo.is_some() {
            return Ok(());
        }
        let Some(photo) = self.lease.adapter.profile_photo(&self.access, self.id_token.as_deref()).await else {
            return Ok(());
        };
        let updated = iso(Date::now().as_millis() as i64)?;
        db.prepare(
            r#"UPDATE platform_identities SET metadata=json_set(metadata,'$.photo',?5),
                    response=json_set(response,'$."$updatedAt"',?6)
               WHERE project_id=?1 AND user_id=?2 AND (provider,provider_uid)=(
                   SELECT json_extract(response,'$.provider'),json_extract(response,'$.providerUid')
                   FROM platform_sessions WHERE project_id=?1 AND user_id=?2 AND id=?3 AND provider_credentials=?4)"#,
        )
        .bind_refs(
            [user.project_id.as_str(), user.user_id.as_str(), id, &self.sealed, &photo, &updated]
                .map(D1Type::Text)
                .iter(),
        )?
        .run()
        .await?;
        Ok(())
    }
}

impl Refresh {
    pub(super) async fn reserve(
        request: &Request,
        env: &Env,
        db: &D1Database,
        user: &SessionUser,
        id: &str,
        old: &RenewalSnapshot,
        credentials: &Value,
    ) -> Result<std::result::Result<Self, Response>> {
        let Some(config) = OAuthSnapshot::read(db, &user.project_id).await? else { return Ok(Err(missing()?)) };
        let settings = config.settings(env, &user.project_id)?;
        let metadata: Value = serde_json::from_str(&old.response)?;
        let provider = metadata["provider"].as_str().unwrap_or_default();
        let application = settings.get(&format!("{provider}Appid")).and_then(Value::as_str).unwrap_or_default();
        let secret = settings.get(&format!("{provider}Secret")).and_then(Value::as_str).unwrap_or("{}");
        let adapter = match adapter::Adapter::new(
            request,
            env,
            provider,
            application,
            secret,
            credentials.get(oidc::CREDENTIALS_FIELD),
        )? {
            Ok(adapter) => adapter,
            Err(reason) => return Ok(Err(reason.response()?)),
        };
        let lease = digest(&identifiers::mutation_token()?);
        let now = Date::now().as_millis();
        // `nonce` holds the lease digest, never the token. A reclaim (expired
        // lease) rewrites it atomically, so a caller that lost the race fails
        // `verify` before spending the one-use provider token.
        let sql = format!(
            r#"INSERT INTO platform_session_refresh(project_id,user_id,session_id,nonce,expires_at_ms)
               SELECT ?1,?2,?7,?8,?9 FROM platform_sessions
               WHERE {SESSION_TARGET} AND EXISTS ({ACTIVE_ACCOUNT}) AND expires_at_ms >= ?5
                 AND response=?10 AND provider_credentials IS ?11
                 AND EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=?1 AND p.auth_policy=?12
                             AND {config})
               ON CONFLICT(project_id,user_id,session_id) DO UPDATE
                 SET nonce=excluded.nonce,expires_at_ms=excluded.expires_at_ms
               WHERE platform_session_refresh.expires_at_ms<={CLOCK_MS}
               RETURNING nonce"#,
            config = same_provider_config(13, 14),
        );
        let claim = db
            .prepare(sql)
            .bind_refs(user.active_bindings(now).iter().chain([
                &D1Type::Text(id),
                &D1Type::Text(&lease),
                &D1Type::Real(now as f64 + LEASE_MS),
                &D1Type::Text(&old.response),
                &old.provider_credentials.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&config.auth_policy),
                &D1Type::Text(&config.sequence),
                &config.sealed_settings.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?
            .first::<String>(Some("nonce"))
            .await?;
        if claim.is_none() {
            return Ok(Err(conflict()?));
        }
        Ok(Ok(Self { config, adapter, lease }))
    }

    /// Re-checks the lease, session snapshot and project/provider settings immediately
    /// before the one-use refresh token is sent to the provider. A lease that expired or
    /// a row rewritten by another caller must not spend the token.
    pub(super) async fn verify(
        &self,
        db: &D1Database,
        user: &SessionUser,
        id: &str,
        old: &RenewalSnapshot,
    ) -> Result<bool> {
        let now = Date::now().as_millis();
        let provider = same_provider_config(12, 13);
        let lease = current_lease(10);
        Ok(db
            .prepare(format!(
                r#"SELECT 1 AS current FROM platform_sessions
                   WHERE {SESSION_TARGET} AND EXISTS ({ACTIVE_ACCOUNT}) AND expires_at_ms >= ?5
                     AND response=?8 AND provider_credentials IS ?9
                     AND {lease}
                     AND EXISTS (SELECT 1 FROM platform_projects p
                       WHERE p.id=?1 AND p.auth_policy=?11 AND {provider})"#,
            ))
            .bind_refs(user.active_bindings(now).iter().chain([
                &D1Type::Text(id),
                &D1Type::Text(&old.response),
                &old.provider_credentials.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&self.lease),
                &D1Type::Text(&self.config.auth_policy),
                &D1Type::Text(&self.config.sequence),
                &self.config.sealed_settings.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?
            .first::<u8>(Some("current"))
            .await?
            .is_some())
    }

    pub(super) async fn exchange(
        &self,
        env: &Env,
        user: &SessionUser,
        id: &str,
        previous: &str,
    ) -> Result<std::result::Result<Applied<'_>, Response>> {
        let tokens = match self.adapter.exchange(previous).await {
            Ok(tokens) => tokens,
            Err(error) => return Ok(Err(error.response()?)),
        };
        let stamp = (Date::now().as_millis() as i64)
            .checked_add(tokens.expires_in.saturating_mul(1000))
            .and_then(|ms| iso(ms).ok());
        let Some(expiry) = stamp else { return Ok(Err(adapter::Rejection::Provider.response()?)) };
        let mut credentials = json!({"providerAccessToken":tokens.access,"providerRefreshToken":tokens.refresh});
        if let Some(binding) = tokens.oidc_binding {
            credentials[oidc::CREDENTIALS_FIELD] = serde_json::to_value(binding)?;
        }
        let sealed =
            auth_secrets::seal(env, &user.project_id, &user.user_id, PROVIDER_PURPOSE, id, &credentials.to_string())?;
        Ok(Ok(Applied {
            lease: self,
            sealed,
            expiry,
            photo: tokens.photo,
            access: tokens.access,
            id_token: tokens.id_token,
        }))
    }

    pub(super) fn release(&self, db: &D1Database, user: &SessionUser, id: &str) -> Result<D1PreparedStatement> {
        db.prepare(
            "DELETE FROM platform_session_refresh WHERE project_id=?1 AND user_id=?2 AND session_id=?3 AND nonce=?4",
        )
        .bind_refs([user.project_id.as_str(), user.user_id.as_str(), id, &self.lease].map(D1Type::Text).iter())
    }
}

pub(super) fn same_provider_config(sequence: usize, sealed: usize) -> String {
    format!(
        r#"coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'')=?{sequence}
      AND (SELECT sealed_settings FROM platform_project_oauth2
           WHERE project_id=p.id AND project_sequence=?{sequence}) IS ?{sealed}"#
    )
}

pub(super) fn current_lease(nonce: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM platform_session_refresh r
      WHERE (r.project_id,r.user_id,r.session_id)=(?1,?2,?7) AND r.nonce=?{nonce} AND r.expires_at_ms>{CLOCK_MS})"
    )
}

pub(super) fn conflict() -> Result<Response> {
    http::error(409, "general_conflict", "The session or provider settings changed concurrently. Retry the request.")
}
