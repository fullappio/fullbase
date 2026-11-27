use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result, Url,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    AUTHORIZED, Grant, Invitee, MODELS, OWNER, clear_profile_fields, model, private_json, stamp, team_missing,
};
use crate::{
    access::Denial,
    account::{input, invalid_parameter, iso},
    auth_secrets,
    collections::decode_id,
    databases::valid_id,
    email::Mailer,
    http::{self, registered_redirect as valid_redirect},
    identifiers, session,
};

const PURPOSE: &str = "team-invitation";

#[derive(Deserialize)]
struct Project {
    hosts: String,
    name: String,
}

pub(super) async fn create(
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    team: &str,
    id: &str,
    invitee: &Invitee,
    roles: &[String],
    redirect: &str,
) -> Result<Response> {
    if invitee.email.is_empty() {
        return http::error(503, "general_phone_disabled", "Phone provider not configured");
    }
    let settings = db
        .prepare(
            "SELECT p.platform_hosts AS hosts, t.name FROM platform_projects p
         JOIN platform_teams t ON t.project_id = p.id
         WHERE p.id = ?1 AND t.id = ?2",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(team)])?
        .first::<Project>(None)
        .await?;
    let Some(settings) = settings else {
        return team_missing();
    };
    let source: Vec<String> = serde_json::from_str(&settings.hosts)?;
    let Some(url) = valid_redirect(redirect, &source) else {
        return invalid_parameter("url", "Redirect URL must use a hostname registered for the project.");
    };
    let active = db.prepare(
        "SELECT id FROM platform_memberships WHERE project_id = ?1 AND team_id = ?2 AND user_id = ?3 AND confirmed = 0",
    ).bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(team), &D1Type::Text(&invitee.id)])?
        .first::<String>(Some("id")).await?;
    let id = active.as_deref().unwrap_or(id);
    let nonce = identifiers::mutation_token()?;
    let token = identifiers::random_hex::<128>()?;
    let digest = session::digest(&token);
    let url = invite_link(url, team, &settings.name, id, &invitee.id, &token);
    let content = auth_secrets::seal(env, &grant.project, &invitee.id, PURPOSE, id, url.as_str())?;
    let date = stamp()?;
    let roles = serde_json::to_string(roles)?;
    let save = db
        .prepare(format!(
            "INSERT INTO platform_memberships (project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,
                                           invited_at,invite_digest,mutation_id)
         SELECT ?1, ?9, t.id, ?10, ?11, 0, ?12, ?12, ?12, ?13, ?14
         FROM platform_teams t JOIN platform_users u ON u.project_id = t.project_id AND u.id = ?10
         JOIN platform_projects p ON p.id = t.project_id
         WHERE t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER}
           AND u.enabled = 1 AND u.email = ?15 AND p.platform_hosts = ?16
           AND coalesce(json_extract(p.auth_policy,'$.invites'),1)
         ON CONFLICT (project_id, team_id, user_id) DO UPDATE SET
           invited_at = excluded.invited_at, updated_at = excluded.updated_at,
           invite_digest = excluded.invite_digest, mutation_id = excluded.mutation_id
         WHERE platform_memberships.confirmed = 0 AND platform_memberships.id = excluded.id
         ON CONFLICT DO NOTHING RETURNING id",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(team),
            &D1Type::Text(id),
            &D1Type::Text(&invitee.id),
            &D1Type::Text(&roles),
            &D1Type::Text(&date),
            &D1Type::Text(&digest),
            &D1Type::Text(&nonce),
            &D1Type::Text(&invitee.email),
            &D1Type::Text(&settings.hosts),
        ]))?;
    let enqueue = db.prepare(
        "INSERT INTO platform_team_invite_mail (project_id, membership_id, revision, destination, digest, content, state)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, 'pending'
         WHERE EXISTS (SELECT 1 FROM platform_memberships WHERE project_id = ?1 AND id = ?2 AND mutation_id = ?3)
         ON CONFLICT (project_id,membership_id) DO UPDATE SET revision = excluded.revision,
             destination = excluded.destination, digest = excluded.digest, content = excluded.content,
             state = 'pending', attempt_at_ms = NULL, message_id = NULL",
    ).bind_refs([
        &D1Type::Text(&grant.project), &D1Type::Text(id), &D1Type::Text(&nonce), &D1Type::Text(&invitee.email),
        &D1Type::Text(&digest), &D1Type::Text(&content),
    ])?;
    let log = db.prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?8 || '.memberships.' || ?9 || '.create',
               'membership.create', 'team/' || ?8,
               json_set(response, '$.userPhone', '', '$.userAccessedAt', '', '$.mfa', json('false')), ?10
         FROM ({MODELS} WHERE m.project_id = ?1 AND m.team_id = ?8 AND m.id = ?9 AND m.mutation_id = ?11 AND {AUTHORIZED})",
    )).bind_refs(grant.bindings().iter().chain([
        &D1Type::Text(team), &D1Type::Text(id), &D1Type::Text(&date), &D1Type::Text(&nonce),
    ]))?;
    let mut writes = Vec::new();
    invitee.prepare_account(db, grant, team, &nonce, &mut writes)?;
    let slot = writes.len();
    writes.extend([save, enqueue, log]);
    invitee.finish_account(db, grant, &nonce, &mut writes)?;
    let result = db.batch(writes).await?;
    if result[slot].results::<Value>()?.is_empty() {
        let exists = db
            .prepare(
                "SELECT confirmed FROM platform_memberships WHERE project_id = ?1 AND team_id = ?2 AND user_id = ?3",
            )
            .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(team), &D1Type::Text(&invitee.id)])?
            .first::<u8>(Some("confirmed"))
            .await?;
        return if exists == Some(1) {
            already_confirmed()
        } else {
            http::error(
                409,
                "membership_already_exists",
                "Membership with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
            )
        };
    }
    let mut member = model(db, grant, team, id)
        .await?
        .ok_or_else(|| worker::Error::RustError("invited membership disappeared".into()))?;
    clear_profile_fields(&mut member);
    member["userId"] = json!(invitee.id);
    private_json(&member, 201)
}

fn invite_link(mut url: Url, team: &str, name: &str, member: &str, user: &str, secret: &str) -> Url {
    let keys = ["teamId", "teamName", "membershipId", "userId", "secret"];
    let existing: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| !keys.contains(&key.as_ref()))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(existing).extend_pairs(keys.into_iter().zip([team, name, member, user, secret]));
    url
}

const SENDABLE: &str = "EXISTS (
    SELECT 1 FROM platform_memberships m JOIN platform_users u ON (u.project_id,u.id) = (m.project_id,m.user_id)
    JOIN platform_projects p ON p.id = m.project_id
    WHERE (m.project_id,m.id) = (q.project_id,q.membership_id) AND m.confirmed = 0 AND m.invite_digest = q.digest
      AND u.email = q.destination AND u.enabled = 1 AND coalesce(json_extract(p.auth_policy,'$.invites'),1)
)";

#[derive(Deserialize)]
struct Job {
    project_id: String,
    membership_id: String,
}

#[derive(Deserialize)]
struct Mail {
    revision: String,
    destination: String,
    content: String,
    user_id: String,
    team_name: String,
    hosts: String,
}

pub(crate) async fn send_pending_mail(env: &Env) -> Result<()> {
    let Some(mailer) = Mailer::new(env)? else {
        return Ok(());
    };
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as f64;
    db.prepare(
        "UPDATE platform_team_invite_mail SET state = 'uncertain'
         WHERE rowid IN (SELECT rowid FROM platform_team_invite_mail
             WHERE state = 'sending' AND attempt_at_ms < ?1 - 120000 LIMIT 500)",
    )
    .bind_refs([&D1Type::Real(now)])?
    .run()
    .await?;
    let pending = db
        .prepare(format!(
            "SELECT q.project_id, q.membership_id FROM platform_team_invite_mail q
         WHERE q.state = 'pending' AND (q.attempt_at_ms IS NULL OR q.attempt_at_ms < ?1 - 60000)
           AND {SENDABLE}
         ORDER BY q.attempt_at_ms, q.membership_id LIMIT 16",
        ))
        .bind_refs([&D1Type::Real(now)])?
        .all()
        .await?
        .results::<Job>()?;
    for job in pending {
        if dispatch(env, &db, &mailer, &job).await.is_err() {
            worker::console_error!("Could not complete a pending team invitation email");
        }
    }
    Ok(())
}

async fn dispatch(env: &Env, db: &D1Database, mailer: &Mailer, job: &Job) -> Result<()> {
    let now = Date::now().as_millis() as f64;
    let args = [D1Type::Text(&job.project_id), D1Type::Text(&job.membership_id), D1Type::Real(now)];
    let claimed = db.prepare(format!(
        "UPDATE platform_team_invite_mail AS q SET state = 'sending', attempt_at_ms = ?3
         WHERE q.project_id = ?1 AND q.membership_id = ?2 AND state = 'pending'
           AND (attempt_at_ms IS NULL OR attempt_at_ms < ?3 - 60000) AND {SENDABLE}
         RETURNING revision, destination, content,
           (SELECT user_id FROM platform_memberships WHERE project_id = ?1 AND id = ?2) AS user_id,
           (SELECT t.name FROM platform_teams t JOIN platform_memberships m ON (t.project_id,t.id) = (m.project_id,m.team_id)
            WHERE m.project_id = ?1 AND m.id = ?2) AS team_name,
           (SELECT platform_hosts FROM platform_projects WHERE id = ?1) AS hosts",
    )).bind_refs(args.iter())?.first::<Mail>(None).await?;
    let Some(mail) = claimed else {
        return Ok(());
    };
    let link = auth_secrets::open(env, &job.project_id, &mail.user_id, PURPOSE, &job.membership_id, &mail.content)?;
    let name = mail.team_name.replace(['\r', '\n'], " ");
    let subject = format!("Invitation to join {name}");
    let text = format!("You have been invited to join {name}. Open the link to accept your invitation.\n\n{link}");
    let hosts: Vec<String> = serde_json::from_str(&mail.hosts)?;
    let (state, id) = if valid_redirect(&link, &hosts).is_some() {
        mailer.send(&mail.destination, &subject, &text).await?
    } else {
        ("failed", None)
    };
    db.prepare(
        "UPDATE platform_team_invite_mail SET state = ?5, message_id = ?6
         WHERE project_id = ?1 AND membership_id = ?2 AND revision = ?4 AND attempt_at_ms = ?3
           AND state IN ('sending', 'uncertain')",
    )
    .bind_refs(args.iter().chain([
        &D1Type::Text(&mail.revision),
        &D1Type::Text(state),
        &id.as_deref().map_or(D1Type::Null, D1Type::Text),
    ]))?
    .run()
    .await?;
    Ok(())
}

fn already_confirmed() -> Result<Response> {
    http::error(409, "membership_already_confirmed", "Membership is already confirmed.")
}

#[derive(Deserialize)]
struct Candidate {
    team_id: String,
    user_id: String,
    digest: Option<String>,
    confirmed: u8,
    enabled: u8,
    reset: u8,
    minimum_factors: u8,
    profile: String,
    policy: String,
}

const ACCEPTED: &str = "EXISTS (SELECT 1 FROM platform_memberships m
    WHERE m.project_id = ?1 AND m.id = ?2 AND m.user_id = ?3 AND m.confirmed = 1 AND m.mutation_id = ?4)";

pub(super) async fn accept(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
    team: &str,
    membership: &str,
) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        user_id: String,
        secret: String,
    }
    let Some(team) = decode_id(team) else {
        return invalid_parameter("teamId", "Value is not a valid identifier");
    };
    let Some(id) = decode_id(membership) else {
        return invalid_parameter("membershipId", "Value is not a valid identifier");
    };
    let body = match input::<Input>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if !valid_id(&body.user_id) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    if body.secret.is_empty() || body.secret.len() > 256 {
        return invalid_parameter("secret", "Value must be between 1 and 256 characters");
    }
    let row = db.prepare(
        "SELECT m.team_id, m.user_id, m.invite_digest AS digest, m.confirmed, u.enabled,
              u.password_reset_required AS reset, u.minimum_factors, u.account_profile AS profile, p.auth_policy AS policy
         FROM platform_memberships m JOIN platform_users u ON (u.project_id,u.id) = (m.project_id,m.user_id)
         JOIN platform_projects p ON p.id = m.project_id
         WHERE m.project_id = ?1 AND m.id = ?2",
    ).bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?.first::<Candidate>(None).await?;
    let Some(row) = row else {
        return http::error(404, "membership_not_found", "Membership with the requested ID could not be found.");
    };
    let team_exists = db
        .prepare("SELECT 1 AS present FROM platform_teams WHERE project_id = ?1 AND id = ?2")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&team)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    if !team_exists {
        return team_missing();
    }
    if row.team_id != team {
        return http::error(404, "team_membership_mismatch", "The membership ID does not belong to the team ID.");
    }
    let digest = session::digest(&body.secret);
    if !row.digest.as_deref().is_some_and(|expected| utopia_auth::hash_equals(expected.as_bytes(), digest.as_bytes())) {
        return invalid_secret();
    }
    if body.user_id != row.user_id || (!grant.actor.is_empty() && grant.actor != row.user_id) {
        return http::error(401, "team_invite_mismatch", "The invite does not belong to the current user.");
    }
    if row.confirmed != 0 {
        return already_confirmed();
    }
    if row.enabled == 0 {
        return Denial::Blocked.response();
    }
    if row.reset != 0 {
        return Denial::PasswordResetRequired.response();
    }
    let guest = grant.actor.is_empty();
    if guest && row.minimum_factors > 1 {
        return Denial::MoreFactorsRequired.response();
    }
    let mut profile: Value = serde_json::from_str(&row.profile)?;
    let email = profile["email"].as_str().unwrap_or_default();
    let phone = profile["phone"].as_str().unwrap_or_default();
    let proof = match (email.is_empty(), phone.is_empty()) {
        (false, true) => Some(("emailVerification", "email", email.to_owned(), "email")),
        (true, false) => Some(("phoneVerification", "phone", phone.to_owned(), "sms")),
        _ => None,
    };
    if guest && proof.is_none() {
        return http::error(401, "user_unauthorized", "Sign in to accept this invitation.");
    }
    let reset_credentials = guest && proof.as_ref().is_some_and(|(field, ..)| profile[field] != true);
    let now = Date::now().as_millis() as i64;
    let date = iso(now)?;
    let nonce = identifiers::mutation_token()?;
    let claim = db
        .prepare(format!(
            "UPDATE platform_memberships SET confirmed = 1, joined_at = ?12, updated_at = ?12, mutation_id = ?13
         WHERE project_id = ?1 AND team_id = ?8 AND id = ?9 AND user_id = ?10 AND invite_digest = ?11 AND confirmed = 0
           AND EXISTS (SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
               WHERE u.project_id = ?1 AND u.id = ?10 AND u.account_profile = ?14 AND u.enabled = 1
                 AND u.password_reset_required = 0 AND p.rest_enabled = 1 AND p.auth_policy = ?15
                 AND ((?2 = '' AND u.minimum_factors = 1) OR (?2 = ?10 AND {AUTHORIZED})))
         RETURNING id",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(&team),
            &D1Type::Text(&id),
            &D1Type::Text(&row.user_id),
            &D1Type::Text(&digest),
            &D1Type::Text(&date),
            &D1Type::Text(&nonce),
            &D1Type::Text(&row.profile),
            &D1Type::Text(&row.policy),
        ]))?;
    let identity = [D1Type::Text(&grant.project), D1Type::Text(&id), D1Type::Text(&row.user_id), D1Type::Text(&nonce)];
    let mut writes = vec![claim];
    if let Some((field, _, _, kind)) = &proof {
        profile[*field] = Value::Bool(true);
        profile["$updatedAt"] = json!(date);
        if reset_credentials {
            profile["mfa"] = Value::Bool(false);
            profile["passwordUpdate"] = json!("");
            profile["passwordPwned"] = Value::Null;
            if let Some(targets) = profile["targets"].as_array_mut() {
                targets.retain(|target| target["providerType"] == *kind);
            }
            // Accepting from a link proves one address; the other belongs to
            // whoever registered the account and is dropped with the rest.
            if *kind == "email" {
                profile["phone"] = json!("");
                profile["phoneVerification"] = Value::Bool(false);
            } else {
                profile["email"] = json!("");
                profile["emailVerification"] = Value::Bool(false);
                for name in
                    ["emailCanonical", "emailIsCanonical", "emailIsCorporate", "emailIsDisposable", "emailIsFree"]
                {
                    profile[name] = Value::Null;
                }
            }
            remove_credentials(db, &mut writes, &identity)?;
        }
        let profile = profile.to_string();
        writes.push(
            db.prepare(format!(
                "UPDATE platform_users SET account_profile = ?5,
                email = CASE WHEN ?6 = 1 AND ?8 = 'sms' THEN NULL ELSE email END,
                password_hash = CASE WHEN ?6 = 1 THEN NULL ELSE password_hash END,
                password_history = CASE WHEN ?6 = 1 THEN '[]' ELSE password_history END,
                password_changed_at_ms = CASE WHEN ?6 = 1 THEN NULL ELSE password_changed_at_ms END,
                password_algorithm = CASE WHEN ?6 = 1 THEN 'argon2' ELSE password_algorithm END,
                password_options = CASE WHEN ?6 = 1 THEN ?7 ELSE password_options END,
                minimum_factors = CASE WHEN json_extract(?5,'$.mfa') THEN 2 ELSE 1 END
             WHERE project_id = ?1 AND id = ?3 AND {ACCEPTED}",
            ))
            .bind_refs(identity.iter().chain([
                &D1Type::Text(&profile),
                &D1Type::Integer(i32::from(reset_credentials)),
                // `User::revokeCredentials`: `new Argon2()`'s options, `type` included
                // (src/Appwrite/Utopia/Database/Documents/User.php:528-532).
                &D1Type::Text(r#"{"type":"argon2","memory_cost":65536,"time_cost":4,"threads":3}"#),
                &D1Type::Text(*kind),
            ]))?,
        );
    }
    let mut cookie = None;
    if guest && let Some((_, provider, destination, _)) = proof {
        let policy: Value = serde_json::from_str(&row.policy)?;
        let duration = policy["duration"].as_i64().unwrap_or(31_536_000);
        let expires = now + duration * 1000;
        let secret = identifiers::random_hex::<128>()?;
        let digest = session::digest(&secret);
        let new_id = identifiers::unique()?;
        let session = json!({"$id": new_id, "$createdAt": date, "$updatedAt": date,
            "expire": iso(expires)?, "userId": row.user_id, "provider": provider, "providerUid": destination,
            "factors": [provider], "ip": request.headers().get("CF-Connecting-IP")?.unwrap_or_default()});
        writes.push(db.prepare(format!(
            "INSERT INTO platform_sessions (project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session)
             SELECT ?1,?3,?5,?6,?7,?8,1,?9,0 WHERE {ACCEPTED}",
        )).bind_refs(identity.iter().chain([
            &D1Type::Text(&new_id), &D1Type::Text(&digest), &D1Type::Real(now as f64),
            &D1Type::Real(expires as f64), &D1Type::Text(&session.to_string()),
        ]))?);
        cookie = Some((session::encode(&row.user_id, secret)?, expires));
    }
    let select =
        format!("SELECT response FROM ({MODELS} WHERE m.project_id = ?1 AND m.id = ?3 AND m.mutation_id = ?4)");
    let event = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?5 || '.memberships.' || ?3 || '.update.status',
                'membership.update', 'team/' || ?5,
                json_set(response, '$.userPhone', '', '$.userAccessedAt', '', '$.mfa', json('false')), ?6
         FROM ({select})",
    ))
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(&grant.actor),
            &D1Type::Text(&id),
            &D1Type::Text(&nonce),
            &D1Type::Text(&team),
            &D1Type::Text(&date),
        ])?;
    writes.push(event);
    writes.push(db.prepare(select).bind_refs([
        &D1Type::Text(&grant.project),
        &D1Type::Text(&row.user_id),
        &D1Type::Text(&id),
        &D1Type::Text(&nonce),
    ])?);
    let results = match db.batch(writes).await {
        Ok(results) => results,
        Err(error) => {
            worker::console_error!("team invitation accept batch failed: {error}");
            return Err(error);
        }
    };
    if results[0].results::<Value>()?.is_empty() {
        let currently_confirmed = db
            .prepare(
                "SELECT confirmed FROM platform_memberships WHERE project_id = ?1 AND id = ?2 AND invite_digest = ?3",
            )
            .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id), &D1Type::Text(&digest)])?
            .first::<u8>(Some("confirmed"))
            .await?;
        return if currently_confirmed == Some(1) { already_confirmed() } else { invalid_secret() };
    }
    #[derive(Deserialize)]
    struct Model {
        response: String,
    }
    let model = results
        .last()
        .expect("membership batch contains final model")
        .results::<Model>()?
        .into_iter()
        .next()
        .ok_or_else(|| worker::Error::RustError("confirmed membership disappeared".into()))?;
    let mut member: Value = serde_json::from_str(&model.response)?;
    clear_profile_fields(&mut member);
    member["userId"] = json!(row.user_id);
    let mut response = private_json(&member, 200)?;
    if let Some((secret, expires)) = cookie {
        session::headers(&mut response, request, &grant.project, Some(&secret), expires)?;
    }
    Ok(response)
}

fn remove_credentials<'a>(
    db: &D1Database,
    writes: &mut Vec<D1PreparedStatement>,
    bindings: &[D1Type<'a>; 4],
) -> Result<()> {
    for table in [
        "platform_sessions",
        "platform_mfa_challenges",
        "platform_account_tokens",
        "platform_passkeys",
        "platform_passkey_challenges",
        "platform_passkey_tokens",
        "platform_passkey_handles",
    ]
    .into_iter()
    .chain(crate::account::identities::OWNED_TABLES)
    {
        writes.push(
            db.prepare(format!("DELETE FROM {table} WHERE project_id = ?1 AND user_id = ?3 AND {ACCEPTED}",))
                .bind_refs(bindings.iter())?,
        );
    }
    writes.push(
        db.prepare(format!(
            "UPDATE platform_mfa SET totp_id = NULL, totp_secret = NULL, totp_verified = 0, totp_step = -1,
            recovery_codes = '[]', revision = revision + 1, mutation_id = NULL
         WHERE project_id = ?1 AND user_id = ?3 AND {ACCEPTED}",
        ))
        .bind_refs(bindings.iter())?,
    );
    Ok(())
}

fn invalid_secret() -> Result<Response> {
    http::error(
        401,
        "team_invalid_secret",
        "The team invitation secret is invalid. Please request a new invitation and try again.",
    )
}
