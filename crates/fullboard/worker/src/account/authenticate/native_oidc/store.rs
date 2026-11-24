use serde::Deserialize;
use serde_json::{Value, json};
use utopia_emails::Email;
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{access::Denial, account::oauth2::oidc, auth_secrets, http, identifiers, session::SessionUser};

use super::{
    super::{
        NewSession, OPEN_PROJECT, account_profile, contact_target, devices, email_policy, inserted, iso,
        oauth2_proofs::Proof, password, valid_email,
    },
    Grant, Input, OAuthSnapshot, Reservation,
    token::Verified,
};

// Use the same resolution inside the write as in the read. A session restored from the
// source can identify an account even before its identity record has been reconstructed.
const RESOLVE: &str = r#"SELECT id,origin FROM (
    SELECT json_extract(?5,'$.activeId') AS id,0 AS origin,0 AS preference
      WHERE json_extract(?5,'$.activeId') IS NOT NULL
    UNION ALL
    SELECT user_id,1,-created_at_ms FROM platform_sessions
      WHERE project_id=?1 AND json_extract(response,'$.provider')=json_extract(?5,'$.provider')
        AND json_extract(response,'$.providerUid')=json_extract(?5,'$.subject')
    UNION ALL
    SELECT user_id,2,0 FROM platform_identities
      WHERE project_id=?1 AND provider=json_extract(?5,'$.provider')
        AND provider_uid=json_extract(?5,'$.subject')
    UNION ALL
    SELECT id,3,source_sequence FROM platform_users
      WHERE project_id=?1 AND email IN (json_extract(?5,'$.rawEmail'),json_extract(?5,'$.email'))
    UNION ALL
    SELECT user_id,4,coalesce(source_sequence,rowid) FROM platform_identities
      WHERE project_id=?1 AND lower(provider_email)=json_extract(?5,'$.rawEmail')
) ORDER BY origin,preference,id LIMIT 1"#;

const MARKER: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";

// The project policy, provider configuration, API key and all authentication grounds
// must still be current at the point at which an account is chosen for the new session.
const CURRENT: &str = r#"coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'') = json_extract(?6,'$.generation')
    AND (SELECT o.sealed_settings FROM platform_project_oauth2 o
         WHERE o.project_id=p.id AND o.project_sequence=json_extract(?6,'$.generation'))
        IS json_extract(?6,'$.providerSettings')
    AND CAST(unixepoch('subsec')*1000 AS INTEGER) < json_extract(?6,'$.validUntil')
    AND (p.sessions_invalidated_at_ms IS NULL OR p.sessions_invalidated_at_ms < ?4)
    AND (json_extract(?5,'$.activeId') IS NULL OR (
      (json_extract(?5,'$.jwtExpiry') IS NULL OR CAST(unixepoch('subsec')*1000 AS INTEGER) < json_extract(?5,'$.jwtExpiry'))
      AND (json_extract(?5,'$.sessionId')='' OR EXISTS (
        SELECT 1 FROM platform_sessions s JOIN platform_users a ON (a.project_id,a.id)=(s.project_id,s.user_id)
        WHERE s.project_id=p.id AND s.user_id=json_extract(?5,'$.activeId')
          AND s.id=json_extract(?5,'$.sessionId') AND s.secret_digest=json_extract(?5,'$.sessionDigest')
          AND s.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER) AND s.factors>=a.minimum_factors
          AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>p.sessions_invalidated_at_ms)
      ))
    ))"#;

const IDENTITY_UNCHANGED: &str = r#"(SELECT json_array(i.id,i.response,i.metadata,i.credentials)
     FROM platform_identities i WHERE i.project_id=?1 AND i.provider=json_extract(?5,'$.provider')
       AND i.provider_uid=json_extract(?5,'$.subject')) IS json_extract(?6,'$.identitySnapshot')"#;

const EMAIL_FREE: &str = r#"(json_extract(?5,'$.rawEmail') IS NULL OR NOT EXISTS (
       SELECT 1 FROM platform_identity_emails m WHERE m.project_id=?1 AND lower(m.email)=json_extract(?5,'$.rawEmail')
         AND m.user_id<>json_extract(?6,'$.user')
    )) AND (json_extract(?5,'$.activeId') IS NULL OR NOT EXISTS (
       SELECT 1 FROM platform_users a WHERE a.project_id=?1 AND a.id<>json_extract(?6,'$.user')
         AND a.email=json_extract(?5,'$.rawEmail')
    ))"#;

pub(super) struct SignIn<'a> {
    pub snapshot: OAuthSnapshot,
    pub input: Input,
    pub verified: Verified,
    pub active: Option<SessionUser>,
    pub grant: Grant,
    pub browser_refresh: Option<&'a str>,
    pub oidc_binding: Option<&'a oidc::Binding>,
    pub token_only: bool,
}

#[derive(Deserialize)]
struct Account {
    id: String,
    origin: u8,
    enabled: u8,
    password_reset_required: u8,
    email: Option<String>,
    account_profile: String,
    security_mutation_id: Option<String>,
    source_sequence: i64,
    identity_id: Option<String>,
    identity_owner: Option<String>,
    identity_response: Option<String>,
    identity_metadata: Option<String>,
    identity_credentials: Option<String>,
    identity_snapshot: Option<String>,
    email_taken: u8,
    active_email_taken: u8,
}

struct EmailProof {
    provider: Option<String>,
    normalized: Option<String>,
    delivery: Option<String>,
    verified: bool,
    parsed: bool,
}

impl EmailProof {
    fn from_claims(claims: &Value, canonicalize: bool) -> Self {
        let provider = claims["email"].as_str().filter(|email| !email.is_empty() && *email != "0").map(str::to_owned);
        let normalized = provider.as_deref().map(str::to_ascii_lowercase);
        let parsed = normalized.as_deref().and_then(valid_email);
        let verified = claims["email_verified"] == true
            || claims["email_verified"] == 1
            || claims["email_verified"]
                .as_str()
                .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1" | "on" | "yes"));
        let delivery = if canonicalize && verified {
            parsed
                .as_ref()
                .and_then(|email| {
                    let canonical = email.canonical().ok()?;
                    let address = canonical.address();
                    let local = std::str::from_utf8(&address).ok()?.split_once('@')?.0;
                    Some(format!("{local}@{}", std::str::from_utf8(email.domain()).ok()?))
                })
                .or_else(|| normalized.clone())
        } else {
            normalized.clone()
        };
        Self { provider, normalized, delivery, verified, parsed: parsed.is_some() }
    }

    fn address(&self) -> Option<Email> {
        self.normalized.as_deref().and_then(valid_email)
    }
}

impl SignIn<'_> {
    pub(super) async fn issue(
        mut self,
        request: &Request,
        env: &Env,
        db: &D1Database,
        reservation: &Reservation,
    ) -> Result<Response> {
        let claims = &self.verified.claims;
        let sub = claims["sub"].as_str().expect("verified subject");
        let email = EmailProof::from_claims(claims, self.grant.policy.canonical_emails);
        let subject = json!({
            "provider": self.input.provider, "subject":sub,
            "rawEmail":email.normalized, "email":email.delivery,
            "activeId":self.active.as_ref().map(|user| &user.user_id),
            "sessionId":self.active.as_ref().map(|user| &user.session_id),
            "sessionDigest":self.active.as_ref().map(|user| &user.digest),
            "jwtExpiry":self.active.as_ref().and_then(|user| user.jwt_expires_at_ms),
        })
        .to_string();
        let name = claims["name"].as_str().filter(|name| !name.is_empty()).unwrap_or(&self.input.name);
        if name.chars().count() > 128 {
            return http::error(
                400,
                "general_argument_invalid",
                "Invalid `name` param: Value must be a valid string and no longer than 128 chars",
            );
        }
        let photo = claims["picture"].as_str().filter(|photo| photo.len() <= 2048).unwrap_or_default();

        for _ in 0..4 {
            self.grant.now = Date::now().as_millis() as i64;
            if self.grant.now as f64 >= self.verified.valid_until_ms {
                return super::token::Rejection::Invalid("Token expired").response();
            }
            let account = account(db, &self.grant, &subject).await?;
            if let Some(account) = &account {
                if account.enabled == 0 {
                    return Denial::Blocked.response();
                }
                if (self.active.is_some() && (account.active_email_taken != 0 || account.email_taken != 0))
                    || account.identity_owner.as_ref().is_some_and(|owner| *owner != account.id)
                {
                    return conflict();
                }
                if account.origin >= 3 && !email.verified {
                    return bad_request();
                }
                if account.identity_id.is_none() && account.email_taken != 0 {
                    return bad_request();
                }
            } else if self.active.is_some() {
                return bad_request();
            }
            let claim = account.as_ref().is_some_and(|account| {
                account.origin == 3
                    && email.verified
                    && email.parsed
                    && serde_json::from_str::<Value>(&account.account_profile)
                        .is_ok_and(|profile| profile["emailVerification"] != true)
            });
            if !claim && account.as_ref().is_some_and(|account| account.password_reset_required != 0) {
                return Denial::PasswordResetRequired.response();
            }
            let initial_email = account.as_ref().and_then(|account| account.email.as_deref());
            let needs_email = initial_email.is_none() && email.provider.is_some();
            let mut email_metadata = None;
            if needs_email {
                let Some(address) = email.address() else {
                    return http::error(400, "general_invalid_email", "Value must be a valid email address.");
                };
                // An attested address is normalized for delivery within the original provider domain.
                let mut email_policy_for_oidc: super::policy::Policy =
                    serde_json::from_str(&self.grant.policy_document)?;
                if email.verified {
                    email_policy_for_oidc.canonical_emails = false;
                }
                let mut metadata = match email_policy(&address, &email_policy_for_oidc)? {
                    Ok(metadata) => metadata,
                    Err(response) => return Ok(response),
                };
                metadata.insert(
                    "emailIsCanonical".to_owned(),
                    json!(metadata["emailCanonical"].as_str() == email.delivery.as_deref()),
                );
                email_metadata = Some(metadata);
            }
            let user = match &account {
                Some(account) => account.id.clone(),
                None => identifiers::unique()?,
            };
            let effective_email = initial_email.or_else(|| email.delivery.as_deref());
            let mut profile = if let Some(account) = &account {
                serde_json::from_str::<Value>(&account.account_profile)?
            } else {
                account_profile(&user, name, effective_email, self.grant.now)?
            };
            if profile["name"].as_str().is_none_or(str::is_empty) {
                profile["name"] = json!(name);
            }
            let stamp = iso(self.grant.now)?;
            if claim || account.is_none() {
                profile["passwordUpdate"] = json!("");
            }
            if claim {
                profile["emailVerification"] = json!(true);
                profile["phone"] = json!("");
                profile["phoneVerification"] = json!(false);
                profile["mfa"] = json!(false);
                profile["passwordPwned"] = Value::Null;
                if let Some(targets) = profile["targets"].as_array_mut() {
                    targets.retain(|target| target["providerType"] == "email");
                }
            }
            if let Some(metadata) = email_metadata {
                let address = email.delivery.as_deref().expect("validated provider address");
                profile["email"] = json!(address);
                profile["emailVerification"] = json!(profile["emailVerification"] == true || email.verified);
                profile.as_object_mut().expect("account profile").extend(metadata);
                if account.is_some() {
                    if !profile["targets"].is_array() {
                        profile["targets"] = json!([]);
                    }
                    profile["targets"]
                        .as_array_mut()
                        .expect("targets")
                        .push(contact_target(&user, "email", address, &stamp)?);
                }
            }
            profile["$updatedAt"] = json!(stamp);
            let access_expiry = if self.browser_refresh.is_some()
                || (!self.input.access_token.is_empty() && self.input.access_token_expiry > 0)
            {
                iso(self.grant.now + i64::from(self.input.access_token_expiry) * 1000)?
            } else {
                String::new()
            };
            let identity = self.identity(
                env,
                account.as_ref(),
                claim,
                &user,
                sub,
                email.provider.as_deref(),
                photo,
                &stamp,
                &access_expiry,
            )?;
            let credential = if self.token_only {
                LoginCredential::Token(Proof::issue(env, &self.input.provider, self.grant.now)?)
            } else {
                let mut session = NewSession::with_provider(
                    request,
                    &self.grant,
                    &user,
                    (&self.input.provider, "email"),
                    Some(sub),
                    self.grant.policy.duration(),
                    false,
                )?;
                session.model["factors"] = json!(["email", "oauth2"]);
                let name = profile["name"].as_str().unwrap_or_default();
                session.model["userName"] = json!(name);
                session.model["providerAccessTokenExpiry"] = json!(access_expiry);
                LoginCredential::Session(session)
            };
            let old_session = self
                .active
                .as_ref()
                .filter(|user| user.has_session() && user.jwt_expires_at_ms.is_none())
                .map(|user| user.session_id.as_str());
            let write = Write {
                account: account.as_ref(),
                grant: &self.grant,
                project: &self.snapshot,
                subject: &subject,
                profile: &profile,
                effective_email,
                identity: &identity,
                user: &user,
                credential,
                old_session,
                valid_until_ms: self.verified.valid_until_ms,
                claim,
                stamp: &stamp,
                access_token: &self.input.access_token,
                browser_refresh: self.browser_refresh,
                oidc_binding: self.oidc_binding,
            };
            if let Some(response) = write.persist(request, env, db, reservation).await? {
                return Ok(response);
            }
            if account.is_none() && self.grant.limit > 0 && at_capacity(db, &self.grant).await? {
                return http::error(
                    400,
                    "user_count_exceeded",
                    "The current project has exceeded the maximum number of users. Please check your user limit in the Appwrite console.",
                );
            }
        }
        bad_request()
    }

    fn identity(
        &self,
        env: &Env,
        account: Option<&Account>,
        claim: bool,
        user: &str,
        sub: &str,
        provider_email: Option<&str>,
        photo: &str,
        stamp: &str,
        access_expiry: &str,
    ) -> Result<Identity> {
        let existing = account.filter(|account| !claim && account.identity_id.is_some());
        let id = match existing.and_then(|account| account.identity_id.as_deref()) {
            Some(id) => id.to_owned(),
            None => identifiers::unique()?,
        };
        let mut response = match existing.and_then(|account| account.identity_response.as_deref()) {
            Some(response) => serde_json::from_str(response)?,
            None => json!({
                "$id":id,"$createdAt":stamp,"userId":user,"provider":self.input.provider,
                "providerUid":sub,"providerEmail":provider_email.unwrap_or_default(),
                "providerAccessToken":"","providerAccessTokenExpiry":"","providerRefreshToken":"","providerIdToken":""
            }),
        };
        let mut metadata = existing
            .and_then(|account| account.identity_metadata.as_deref())
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_else(|| json!({"photo":"","expire":"","scopes":[]}));
        let mut credentials = match existing.and_then(|account| account.identity_credentials.as_deref()) {
            Some(sealed) => {
                let plaintext = auth_secrets::open(env, &self.grant.project, user, "identity", &id, sealed)?;
                serde_json::from_str::<Value>(&plaintext)?
            }
            None => json!({}),
        };
        if self.browser_refresh.is_some() || !photo.is_empty() {
            metadata["photo"] = json!(photo);
        }
        if !self.input.access_token.is_empty() {
            credentials["providerAccessToken"] = json!(self.input.access_token);
            response["providerAccessTokenExpiry"] = json!(access_expiry);
        }
        if let Some(refresh) = self.browser_refresh {
            credentials["providerRefreshToken"] = json!(refresh);
            if let Some(binding) = self.oidc_binding {
                credentials[oidc::CREDENTIALS_FIELD] = serde_json::to_value(binding)?;
            }
        } else {
            credentials["providerIdToken"] = json!(self.input.id_token);
        }
        response["$updatedAt"] = json!(stamp);
        let credentials =
            auth_secrets::seal(env, &self.grant.project, user, "identity", &id, &credentials.to_string())?;
        let email = response["providerEmail"].as_str().filter(|email| !email.is_empty()).map(str::to_owned);
        Ok(Identity { id, email, response: response.to_string(), metadata: metadata.to_string(), credentials })
    }
}

async fn account(db: &D1Database, grant: &Grant, subject: &str) -> Result<Option<Account>> {
    db.prepare(format!(
        r#"WITH resolved AS ({RESOLVE})
        SELECT u.id, r.origin, u.enabled, u.password_reset_required, u.email, u.account_profile,
          u.security_mutation_id, u.source_sequence,
          i.id AS identity_id, i.user_id AS identity_owner, i.response AS identity_response,
          i.metadata AS identity_metadata, i.credentials AS identity_credentials,
          CASE WHEN i.id IS NOT NULL THEN json_array(i.id,i.response,i.metadata,i.credentials) END AS identity_snapshot,
          EXISTS (SELECT 1 FROM platform_identity_emails m WHERE m.project_id=?1 AND m.user_id<>u.id
                   AND lower(m.email)=json_extract(?5,'$.rawEmail')) AS email_taken,
          EXISTS (SELECT 1 FROM platform_users x WHERE x.project_id=?1 AND x.id<>u.id
                   AND x.email=json_extract(?5,'$.rawEmail')) AS active_email_taken
        FROM resolved r JOIN platform_users u ON (u.project_id,u.id)=(?1,r.id)
        LEFT JOIN platform_identities i ON i.project_id=u.project_id
             AND i.provider=json_extract(?5,'$.provider') AND i.provider_uid=json_extract(?5,'$.subject')"#
    ))
    .bind_refs(grant.bindings().iter().chain([&D1Type::Text(subject)]))?
    .first(None)
    .await
}

struct Identity {
    id: String,
    email: Option<String>,
    response: String,
    metadata: String,
    credentials: String,
}

enum LoginCredential {
    Session(NewSession),
    Token(Proof),
}

struct Write<'a> {
    account: Option<&'a Account>,
    grant: &'a Grant,
    project: &'a OAuthSnapshot,
    subject: &'a str,
    profile: &'a Value,
    effective_email: Option<&'a str>,
    identity: &'a Identity,
    user: &'a str,
    credential: LoginCredential,
    old_session: Option<&'a str>,
    valid_until_ms: f64,
    claim: bool,
    stamp: &'a str,
    access_token: &'a str,
    browser_refresh: Option<&'a str>,
    oidc_binding: Option<&'a oidc::Binding>,
}

impl Write<'_> {
    fn begin(&self, db: &D1Database, mutation: &str) -> Result<D1PreparedStatement> {
        let account = self.account;
        let expected = json!({
            "user":self.user, "origin":account.map(|user| user.origin),
            "profile":account.map(|user| &user.account_profile),
            "newProfile":self.profile.to_string(), "credentialVersion":account.and_then(|user| user.security_mutation_id.as_deref()),
            "sourceSequence":account.map(|user| user.source_sequence), "marker":mutation,
            "identitySnapshot":account.and_then(|user| user.identity_snapshot.as_deref()),
            "hasIdentity":account.is_some_and(|user| user.identity_id.is_some()),
            "email":self.effective_email, "claim":self.claim,
            "generation":self.project.sequence, "providerSettings":self.project.sealed_settings, "validUntil":self.valid_until_ms,
            "passwordOptions":password::current_options(), "limit":self.grant.limit,
        }).to_string();
        let device = devices::login_guard(7);
        let access = format!("SELECT 1 FROM platform_projects p WHERE {OPEN_PROJECT} AND {CURRENT} AND {device}");
        let sql = if account.is_some() {
            format!(
                r#"WITH resolved AS ({RESOLVE})
                UPDATE platform_users AS u SET
                    account_profile=json_extract(?6,'$.newProfile'), email=json_extract(?6,'$.email'),
                    security_mutation_id=json_extract(?6,'$.marker'),
                    password_hash=iif(json_extract(?6,'$.claim'),NULL,password_hash),
                    password_options=iif(json_extract(?6,'$.claim'),json_extract(?6,'$.passwordOptions'),password_options),
                    password_algorithm=iif(json_extract(?6,'$.claim'),'argon2',password_algorithm),
                    password_history=iif(json_extract(?6,'$.claim'),'[]',password_history),
                    password_changed_at_ms=iif(json_extract(?6,'$.claim'),NULL,password_changed_at_ms),
                    password_reset_required=iif(json_extract(?6,'$.claim'),0,password_reset_required),
                    minimum_factors=iif(json_extract(?6,'$.claim'),1,minimum_factors)
                WHERE u.project_id=?1 AND u.id=json_extract(?6,'$.user')
                    AND u.enabled=1 AND (u.password_reset_required=0 OR json_extract(?6,'$.claim'))
                    AND u.account_profile=json_extract(?6,'$.profile')
                    AND u.security_mutation_id IS json_extract(?6,'$.credentialVersion')
                    AND u.source_sequence=json_extract(?6,'$.sourceSequence')
                    AND EXISTS (SELECT 1 FROM resolved r WHERE r.id=u.id AND r.origin=json_extract(?6,'$.origin'))
                    AND {IDENTITY_UNCHANGED}
                    AND ((json_extract(?6,'$.hasIdentity') AND json_extract(?5,'$.activeId') IS NULL) OR ({EMAIL_FREE}))
                    AND EXISTS ({access})
                RETURNING id"#
            )
        } else {
            format!(
                r#"WITH resolved AS ({RESOLVE})
                INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,
                    prefs,account_profile,membership_roles,email,password_options,security_mutation_id,native_registration)
                SELECT ?1,json_extract(?6,'$.user'),1,0,1,'{{}}',json_extract(?6,'$.newProfile'),'[]',
                    json_extract(?6,'$.email'),json_extract(?6,'$.passwordOptions'),json_extract(?6,'$.marker'),1
                WHERE NOT EXISTS (SELECT 1 FROM resolved)
                    AND (json_extract(?6,'$.limit')=0 OR (SELECT count(*) FROM platform_users WHERE project_id=?1)<json_extract(?6,'$.limit'))
                    AND {EMAIL_FREE} AND EXISTS ({access})
                RETURNING id"#
            )
        };
        db.prepare(sql).bind_refs(
            self.grant
                .bindings()
                .iter()
                .chain([&D1Type::Text(self.subject), &D1Type::Text(&expected)])
                .chain(devices::login_bindings(self.grant.device.as_ref()).iter()),
        )
    }

    async fn persist(
        self,
        request: &Request,
        env: &Env,
        db: &D1Database,
        reservation: &Reservation,
    ) -> Result<Option<Response>> {
        let mutation = identifiers::mutation_token()?;
        let args = [self.grant.project.as_str(), self.user, &mutation].map(D1Type::Text);
        let mut statements = vec![self.begin(db, &mutation)?];
        if self.claim {
            for table in ["platform_sessions", "platform_account_tokens", "platform_mfa_challenges"]
                .into_iter()
                .chain(crate::account::identities::OWNED_TABLES)
                .chain(crate::account::passkeys::OWNED_TABLES)
            {
                statements.push(
                    db.prepare(format!("DELETE FROM {table} WHERE project_id=?1 AND user_id=?2 AND EXISTS ({MARKER})"))
                        .bind_refs(args.iter())?,
                );
            }
            statements.push(
                db.prepare(format!(
                    "UPDATE platform_mfa SET totp_id=NULL,totp_secret=NULL,totp_verified=0,totp_step=-1,
                    recovery_codes='[]',revision=revision+1,mutation_id=?3
                 WHERE project_id=?1 AND user_id=?2 AND EXISTS ({MARKER})"
                ))
                .bind_refs(args.iter())?,
            );
            statements.push(
                db.prepare(format!(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,'users.'||?2||'.sessions.delete','','user/'||?2,json_object('userId',?2),?4
                 WHERE EXISTS ({MARKER})"))
                    .bind_refs(args.iter().chain([&D1Type::Text(self.stamp)]))?,
            );
            statements.push(
                db.prepare(format!(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,'users.'||?2||'.email.verified','verification.verified','user/'||?2,
                        json_object('userId',?2),?4 WHERE EXISTS ({MARKER})"))
                    .bind_refs(args.iter().chain([&D1Type::Text(self.stamp)]))?,
            );
        }
        let identity = &self.identity;
        statements.push(db.prepare(format!(
            "INSERT INTO platform_identities(project_id,id,user_id,provider,provider_uid,provider_email,response,metadata,credentials)
             SELECT ?1,?4,?2,json_extract(?5,'$.provider'),json_extract(?5,'$.subject'),?6,?7,?8,?9
             WHERE EXISTS ({MARKER})
             ON CONFLICT(project_id,provider,provider_uid) DO UPDATE
             SET response=excluded.response,metadata=excluded.metadata,credentials=excluded.credentials"
        )).bind_refs(args.iter().chain([
            &D1Type::Text(&identity.id),&D1Type::Text(self.subject),&identity.email.as_deref().map_or(D1Type::Null,D1Type::Text),
            &D1Type::Text(&identity.response),&D1Type::Text(&identity.metadata),&D1Type::Text(&identity.credentials),
        ]))?);
        let mut session = match self.credential {
            LoginCredential::Session(session) => session,
            LoginCredential::Token(proof) => {
                proof.prepare(db, &args, self.subject, self.stamp, &mut statements)?;
                let results = db.batch(statements).await?;
                return if inserted(&results)? { proof.response(self.user).map(Some) } else { Ok(None) };
            }
        };
        let session_secret = if self.access_token.is_empty() && self.browser_refresh.is_none() {
            None
        } else {
            let mut credentials = json!({"providerAccessToken":self.access_token});
            if let Some(refresh) = self.browser_refresh {
                credentials["providerRefreshToken"] = json!(refresh);
            }
            if let Some(binding) = self.oidc_binding {
                credentials[oidc::CREDENTIALS_FIELD] = serde_json::to_value(binding)?;
            }
            Some(auth_secrets::seal(
                env,
                &self.grant.project,
                self.user,
                "session-provider",
                &session.id,
                &credentials.to_string(),
            )?)
        };
        statements.push(db.prepare(format!(
            "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,
                 native_session,device_id,provider_credentials)
             SELECT ?1,?2,?4,?5,?6,?7,2,?8,1,?9,?10 WHERE EXISTS ({MARKER})"
        )).bind_refs(args.iter().chain([
            &D1Type::Text(&session.id),&D1Type::Text(&session.digest),&D1Type::Real(self.grant.now as f64),
            &D1Type::Real(session.expiry as f64),&D1Type::Text(&session.model.to_string()),
            &self.grant.device.as_ref().map_or(D1Type::Null,|device| D1Type::Text(&device.id)),
            &session_secret.as_deref().map_or(D1Type::Null,D1Type::Text),
        ]))?);
        if let Some(old) = self.old_session {
            statements.push(
                db.prepare(format!(
                    "DELETE FROM platform_sessions WHERE project_id=?1 AND user_id=?2 AND id=?4 AND EXISTS ({MARKER})"
                ))
                .bind_refs(args.iter().chain([&D1Type::Text(old)]))?,
            );
        }
        statements.push(reservation.release_with_session(db, self.user, &session.id)?);
        let attached = session.attach(db, self.grant, &mut statements)?;
        let results = db.batch(statements).await?;
        if !inserted(&results)? {
            return Ok(None);
        }
        if !self.access_token.is_empty() {
            // Restore the credential for the authorized caller once the redacted session and audit have committed.
            session.model["providerAccessToken"] = json!(self.access_token);
        }
        if let Some(refresh) = self.browser_refresh {
            session.model["providerRefreshToken"] = json!(refresh);
        }
        Ok(Some(session.response(
            request,
            env,
            self.grant,
            self.profile["name"].as_str().unwrap_or_default(),
            attached,
            &results,
        )?))
    }
}

async fn at_capacity(db: &D1Database, grant: &Grant) -> Result<bool> {
    Ok(db
        .prepare("SELECT count(*) AS users FROM platform_users WHERE project_id=?1")
        .bind_refs([&D1Type::Text(&grant.project)])?
        .first::<u32>(Some("users"))
        .await?
        .is_some_and(|count| count >= grant.limit))
}

fn conflict() -> Result<Response> {
    http::error(409, "user_already_exists", "A user with the same id, email, or phone already exists in this project.")
}

fn bad_request() -> Result<Response> {
    http::error(
        400,
        "general_bad_request",
        "There was an error processing your request. Please check the inputs and try again.",
    )
}
