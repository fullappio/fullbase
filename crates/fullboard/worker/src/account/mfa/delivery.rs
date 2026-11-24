use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use super::open;
use crate::email::Mailer;
pub(super) use crate::email::sender;

#[derive(Deserialize)]
struct Job {
    project_id: String,
    user_id: String,
    id: String,
}

#[derive(Deserialize)]
struct Mail {
    destination: String,
    code: String,
    locale: String,
    project_name: String,
    user_name: String,
}

pub async fn send_pending(env: &Env) -> Result<()> {
    let Some(mailer) = Mailer::new(env)? else {
        return Ok(());
    };
    let db = env.d1("PLATFORM")?;
    let time = Date::now().as_millis() as f64;
    db.prepare(
        "UPDATE platform_mfa_challenges SET delivery_state = 'uncertain'
        WHERE rowid IN (SELECT rowid FROM platform_mfa_challenges
            WHERE delivery_state = 'sending' AND delivery_attempt_at_ms < ?1 - 120000 LIMIT 500)",
    )
    .bind_refs([&D1Type::Real(time)])?
    .run()
    .await?;
    let jobs = db.prepare("SELECT c.project_id, c.user_id, c.id FROM platform_mfa_challenges c
        JOIN platform_users u ON (u.project_id, u.id) = (c.project_id, c.user_id)
        JOIN platform_projects p ON p.id = c.project_id
        WHERE c.delivery_state IN ('pending','uncertain') AND c.expires_at_ms >= ?1
          AND c.delivery_attempts < 3
          AND (c.delivery_attempt_at_ms IS NULL
               OR c.delivery_attempt_at_ms < ?1 - iif(c.delivery_state = 'uncertain', 300000, 60000))
          AND json_extract(u.account_profile, '$.email') = c.destination
          AND json_extract(u.account_profile, '$.emailVerification') = 1 AND u.enabled = 1 AND u.password_reset_required = 0
          AND p.account_enabled = 1 AND p.rest_enabled = 1 AND coalesce(json_extract(p.auth_policy, '$.mfaFactors.email'), 1)
        ORDER BY c.created_at_ms, c.id LIMIT 16")
        .bind_refs([&D1Type::Real(time)])?.all().await?.results::<Job>()?;
    for job in jobs {
        if dispatch(env, &db, &mailer, &job).await.is_err() {
            worker::console_error!("Could not complete a pending MFA email operation");
        }
    }
    Ok(())
}

async fn dispatch(env: &Env, db: &D1Database, mailer: &Mailer, job: &Job) -> Result<()> {
    let time = Date::now().as_millis() as f64;
    let args = [&D1Type::Text(&job.project_id), &D1Type::Text(&job.user_id), &D1Type::Text(&job.id)];
    let projected = db.prepare(r#"UPDATE platform_mfa_challenges AS c SET delivery_state = 'sending', delivery_attempt_at_ms = ?4,
            delivery_attempts = delivery_attempts + 1
        WHERE c.project_id = ?1 AND c.user_id = ?2 AND c.id = ?3 AND c.delivery_state IN ('pending','uncertain')
          AND c.expires_at_ms >= ?4 AND c.delivery_attempts < 3
          AND (c.delivery_attempt_at_ms IS NULL
               OR c.delivery_attempt_at_ms < ?4 - iif(c.delivery_state = 'uncertain', 300000, 60000))
          AND EXISTS (SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
              WHERE u.project_id = ?1 AND u.id = ?2 AND u.enabled = 1 AND u.password_reset_required = 0
                AND p.account_enabled = 1 AND p.rest_enabled = 1 AND coalesce(json_extract(p.auth_policy, '$.mfaFactors.email'), 1)
                AND json_extract(u.account_profile, '$.email') = c.destination
                AND json_extract(u.account_profile, '$.emailVerification') = 1)
        RETURNING destination, code, locale,
          (SELECT coalesce(nullif(display_name,''), id) FROM platform_projects WHERE id = ?1) AS project_name,
          (SELECT coalesce(json_extract(account_profile, '$.name'), '') FROM platform_users WHERE project_id = ?1 AND id = ?2) AS user_name"#,
    ).bind_refs(args.into_iter().chain([&D1Type::Real(time)]))?.first::<Mail>(None).await?;
    let Some(mail) = projected else {
        return Ok(());
    };
    let otp = open(env, &job.project_id, &job.user_id, "challenge", &job.id, &mail.code)?;
    let (subject, text) = content(&mail, &otp);
    let (state, message) = mailer.send(&mail.destination, &subject, &text).await?;
    db.prepare("UPDATE platform_mfa_challenges SET delivery_state = ?5, delivery_message_id = ?6
        WHERE project_id = ?1 AND user_id = ?2 AND id = ?3 AND delivery_state IN ('sending', 'uncertain') AND delivery_attempt_at_ms = ?4")
        .bind_refs(args.into_iter().chain([
            &D1Type::Real(time), &D1Type::Text(state), &message.as_deref().map_or(D1Type::Null, D1Type::Text),
        ]))?.run().await?;
    Ok(())
}

fn content(mail: &Mail, code: &str) -> (String, String) {
    let localized = |field, default| -> String {
        crate::locale::translate(&mail.locale, &format!("emails.mfaChallenge.{field}"))
            .unwrap_or(default)
            .replace("{{project}}", &mail.project_name)
            .replace("{{user}}", &mail.user_name)
            .replace("{{b}}", "")
            .replace("{{/b}}", "")
    };
    let subject = localized("subject", "Verification Code for {{project}}").replace(['\r', '\n'], " ");
    let hello = localized("hello", "Hello {{user}},");
    let description = localized("description", "Enter this code to confirm your two-step verification in {{project}}.");
    (subject, format!("{hello}\n\n{description}\n\n{code}"))
}
