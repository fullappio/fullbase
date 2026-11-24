//! Mail has no central durable queue in this deployment, and none is invented.
//!
//! `AUTH_EMAIL` sends inline from the operation that needs the message. Each
//! producer keeps its own durable retry state in D1, with a `pending` row that
//! a scheduled sender claims before calling the binding:
//!
//! - `platform_account_tokens.delivery_state` via
//!   `account::email_tokens::maintain`;
//! - `platform_mfa_challenges.delivery_state` via
//!   `account::mfa::send_pending_email`;
//! - `platform_team_invite_mail.state` via `teams::send_pending_mail`.
//!
//! All three are called from the same Cron. They retry only a `pending` row
//! that is still deliverable, and a `sending` row whose attempt went silent is
//! moved to `uncertain`, which is never resent automatically: a response the
//! binding did not confirm may already have delivered. That is the reference
//! mail retry contract, kept in the three tables that own the message content.
//!
//! This census only reports the backlog so it is visible in
//! `platform_worker_jobs`; it never sends, re-arms or deletes a message.

use worker::{Env, Result};

/// Count the messages still waiting for an inline delivery attempt.
pub(crate) async fn backlog(env: &Env) -> Result<usize> {
    let total = env
        .d1("PLATFORM")?
        .prepare(
            r#"SELECT (
                   (SELECT count(*) FROM platform_account_tokens
                    WHERE delivery_state IN ('pending','sending','uncertain'))
                 + (SELECT count(*) FROM platform_mfa_challenges
                    WHERE delivery_state IN ('pending','sending','uncertain'))
                 + (SELECT count(*) FROM platform_team_invite_mail
                    WHERE state IN ('pending','sending','uncertain'))
               ) AS total"#,
        )
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0);
    if total > 0 {
        worker::console_log!("Mail: {total} message(s) wait for an inline retry");
    }
    Ok(total as usize)
}
