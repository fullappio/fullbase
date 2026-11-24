use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{auth_secrets, email::Mailer, http, locale};

use super::{allowed_hosts, console_magic_url};

#[derive(Deserialize)]
struct Job {
    project_id: String,
    user_id: String,
    id: String,
}

#[derive(Deserialize)]
struct Delivery {
    kind: String,
    envelope: String,
    locale: String,
    phrase: String,
    project_name: String,
    user_name: String,
    hosts: String,
    code_origin: Option<String>,
}

const DELIVERABLE: &str = "EXISTS (
    SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
    WHERE u.project_id=t.project_id AND u.id=t.user_id AND u.enabled=1 AND u.email=t.destination
      AND (t.kind NOT IN ('verification','verificationOtp') OR NOT coalesce(json_extract(u.account_profile,'$.emailVerification'),0))
)";

pub async fn maintain(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as f64;
    let expire = db
        .prepare(
            "DELETE FROM platform_account_tokens WHERE rowid IN (
            SELECT rowid FROM platform_account_tokens WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT 500
        )",
        )
        .bind_refs([&D1Type::Real(now)])?;
    let abandoned = db.prepare(
        "UPDATE platform_account_tokens SET delivery_state='uncertain' WHERE rowid IN (
           SELECT rowid FROM platform_account_tokens WHERE delivery_state='sending' AND delivery_attempt_at_ms<?1-120000 LIMIT 500
        )"
    ).bind_refs([&D1Type::Real(now)])?;
    db.batch(vec![expire, abandoned]).await?;

    let Some(mailer) = Mailer::new(env)? else { return Ok(()) };
    let jobs = db
        .prepare(format!(
            "SELECT project_id,user_id,id FROM platform_account_tokens t
         WHERE t.delivery_state IN ('pending','uncertain') AND t.expires_at_ms>=?1 AND t.envelope IS NOT NULL
           AND t.delivery_attempts < 3
           AND (t.delivery_attempt_at_ms IS NULL
                OR t.delivery_attempt_at_ms < ?1 - iif(t.delivery_state='uncertain',300000,60000))
           AND {DELIVERABLE} ORDER BY expires_at_ms,id LIMIT 16"
        ))
        .bind_refs([&D1Type::Real(now)])?
        .all()
        .await?
        .results::<Job>()?;
    for job in jobs {
        if send(env, &db, &mailer, job).await.is_err() {
            worker::console_error!("Could not complete an account email delivery");
        }
    }
    Ok(())
}

async fn send(env: &Env, db: &D1Database, mailer: &Mailer, job: Job) -> Result<()> {
    let now = Date::now().as_millis() as f64;
    let args = [D1Type::Text(&job.project_id), D1Type::Text(&job.user_id), D1Type::Text(&job.id), D1Type::Real(now)];
    let mail = db.prepare(format!(
        "UPDATE platform_account_tokens AS t SET delivery_state='sending',delivery_attempt_at_ms=?4,
             delivery_attempts=delivery_attempts+1
         WHERE (t.project_id,t.user_id,t.id)=(?1,?2,?3) AND t.delivery_state IN ('pending','uncertain')
           AND t.envelope IS NOT NULL AND t.expires_at_ms>=?4 AND t.delivery_attempts < 3
           AND (t.delivery_attempt_at_ms IS NULL
                OR t.delivery_attempt_at_ms < ?4 - iif(t.delivery_state='uncertain',300000,60000))
           AND {DELIVERABLE}
         RETURNING kind,envelope,locale,code_origin,coalesce(json_extract(response,'$.phrase'),'') AS phrase,
         (SELECT coalesce(nullif(display_name,''),id) FROM platform_projects WHERE id=?1) AS project_name,
         (SELECT platform_hosts FROM platform_projects WHERE id=?1) AS hosts,
         (SELECT coalesce(json_extract(account_profile,'$.name'),'') FROM platform_users WHERE project_id=?1 AND id=?2) AS user_name"
    )).bind_refs(args.iter())?.first::<Delivery>(None).await?;
    let Some(mail) = mail else { return Ok(()) };
    let content = auth_secrets::open(env, &job.project_id, &job.user_id, "email-token", &job.id, &mail.envelope)?;
    let hosts = allowed_hosts(env, &job.project_id, &mail.hosts)?;
    let valid = mail.kind.ends_with("Otp")
        || http::registered_redirect(&content, &hosts).is_some()
        || (mail.kind == "magicUrl"
            && worker::Url::parse(&content).ok().is_some_and(|mut link| {
                link.set_query(None);
                console_magic_url(env, link.port()).as_ref() == Some(&link)
            }));
    let destination = if valid { job_destination(db, &args).await? } else { None };
    let (state, receipt) = if let Some(destination) = destination {
        let (subject, text) = message(&mail, &content);
        let otp = mail
            .code_origin
            .as_deref()
            .filter(|origin| http::registered_redirect(origin, &hosts).is_some())
            .map(|origin| (content.as_str(), origin));
        mailer.send_with_otp(&destination, &subject, &text, otp).await?
    } else {
        ("failed", None)
    };
    db.prepare(
        "UPDATE platform_account_tokens SET delivery_state=?5,delivery_message_id=?6,
                    envelope=CASE WHEN ?5 IN ('pending','uncertain') THEN envelope ELSE NULL END
                WHERE (project_id,user_id,id)=(?1,?2,?3) AND delivery_attempt_at_ms=?4
                  AND delivery_state IN ('sending','uncertain')",
    )
    .bind_refs(args.iter().chain([&D1Type::Text(state), &receipt.as_deref().map_or(D1Type::Null, D1Type::Text)]))?
    .run()
    .await?;
    Ok(())
}

async fn job_destination(db: &D1Database, args: &[D1Type<'_>; 4]) -> Result<Option<String>> {
    db.prepare(format!(
        "SELECT destination FROM platform_account_tokens t
        WHERE (project_id,user_id,id)=(?1,?2,?3) AND delivery_attempt_at_ms=?4
          AND delivery_state='sending' AND {DELIVERABLE}"
    ))
    .bind_refs(args.iter())?
    .first(Some("destination"))
    .await
}

fn message(mail: &Delivery, content: &str) -> (String, String) {
    let (family, subject, instructions) = match mail.kind.as_str() {
        "recovery" => ("recovery", "Password reset for {{project}}", "Open the link below to reset your password."),
        "recoveryOtp" => {
            ("otpRecovery", "Password reset code for {{project}}", "Use this code to reset your password.")
        }
        "verification" => (
            "verification",
            "Verify your email address for {{project}}",
            "Open the link below to verify your email address.",
        ),
        "magicUrl" => ("magicSession", "Login to {{project}}", "Open the link below to sign in."),
        "loginOtp" => ("otpSession", "Login code for {{project}}", "Use this code to sign in."),
        _ => (
            "otpVerification",
            "Email verification code for {{project}}",
            "Use this code to verify your email address.",
        ),
    };
    let local = |name: &str, fallback: &str| -> String {
        locale::translate(&mail.locale, &format!("emails.{family}.{name}"))
            .unwrap_or(fallback)
            .replace("{{project}}", &mail.project_name)
            .replace("{{user}}", &mail.user_name)
            .replace("{{b}}", "")
            .replace("{{/b}}", "")
            .replace("{{otp}}", content)
            .replace("{{phrase}}", &mail.phrase)
    };
    let subject = local("subject", subject).replace(['\r', '\n'], " ");
    let hello = local("hello", "Hello {{user}},");
    let instructions = local("description", instructions);
    let phrase = if mail.phrase.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", local("securityPhrase", "Security phrase: {{phrase}}"))
    };
    (subject, format!("{hello}\n\n{instructions}\n\n{content}{phrase}"))
}
