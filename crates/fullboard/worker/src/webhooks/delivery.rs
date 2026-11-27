//! Outbound webhook delivery.
//!
//! Every project event copied to `platform_outbox` fans out to one row per
//! enabled webhook in `platform_webhook_deliveries` (migration 0106). This
//! module claims due rows, checks the event catalogue, signs the payload and
//! performs the HTTP request. Failed attempts stay in the ledger with their
//! attempt counter, error log and a future retry deadline.
//!
//! Integration point: `events::schedule` (the Cron Trigger handler) calls
//! [`drain`] once per invocation, after the other maintenance jobs. A pass
//! claims at most [`BATCH`] rows and stops once [`BUDGET_MS`] has elapsed, so a
//! slow receiver cannot hold the scheduler beyond its wall budget. The HTTP
//! request path never sends webhooks.

use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use sha1::{Digest, Sha1};
use worker::{
    AbortSignal, Date, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Result, Url,
    d1::{D1Database, D1Type},
};

use super::{catalogue, url};
use crate::{auth_secrets, http::API_VERSION};

const DEFAULT_TIMEOUT_MS: u32 = 15_000;
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
const LOG_LIMIT: usize = 10_000;
/// Cloudflare refuses an oversized request header; a webhook may subscribe to
/// 100 long event names. Keep the informative header well below the platform
/// limit instead of turning the delivery into a transport failure.
const EVENTS_HEADER_LIMIT: usize = 8 * 1024;
const CLAIM_LEASE_MS: i64 = 120_000;
const BATCH: usize = 5;
const BUDGET_MS: i64 = 10_000;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const PENDING_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const SECRET_PURPOSE: &str = "webhook-signature";
const PASSWORD_PURPOSE: &str = "webhook-password";

#[derive(Deserialize)]
struct Claimed {
    id: i64,
    project_id: String,
    webhook_id: String,
    outbox_id: i64,
    event: String,
    payload: String,
    actor_id: String,
    attempts: i64,
    claim_token: String,
}

#[derive(Deserialize)]
struct Stored {
    id: String,
    name: String,
    url: String,
    events: String,
    enabled: u8,
    http_user: String,
    http_pass: String,
    secret: String,
}

enum Outcome {
    Delivered { status: u16 },
    Failed { status: Option<u16>, error: String, response_body: String },
}

fn now_ms() -> i64 {
    Date::now().as_millis() as i64
}

fn threshold(env: &Env) -> i64 {
    env.var("_APP_WEBHOOK_MAX_FAILED_ATTEMPTS")
        .ok()
        .and_then(|value| value.to_string().trim().parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(10)
}

/// First retry delay. The reference leaves the schedule to the queue broker;
/// the Cron ledger owns it here, and operators can shorten it for a local
/// campaign or a receiver that recovers quickly.
fn backoff_base_ms(env: &Env) -> i64 {
    env.var("_APP_WEBHOOK_RETRY_BASE_MS")
        .ok()
        .and_then(|value| value.to_string().trim().parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1_000)
}

fn backoff_from(base: i64, attempts: i64) -> i64 {
    let exponent = attempts.clamp(1, 10) as u32;
    (base * (1_i64 << exponent)).min(60 * 60 * 1_000)
}

fn backoff_ms(env: &Env, attempts: i64) -> i64 {
    backoff_from(backoff_base_ms(env), attempts)
}

/// The reference uses a fixed 15 s connect/read timeout. Operators can shorten
/// it for a local campaign; production keeps the reference value.
fn timeout_ms(env: &Env) -> u32 {
    env.var("_APP_WEBHOOK_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.to_string().trim().parse::<u32>().ok())
        .filter(|value| (50..=60_000).contains(value))
        .unwrap_or(DEFAULT_TIMEOUT_MS)
}

fn open_secret(env: &Env, project: &str, id: &str, purpose: &str, sealed: &str) -> Result<Option<String>> {
    if sealed.is_empty() {
        return Ok(None);
    }
    auth_secrets::open(env, project, "", purpose, id, sealed).map(Some)
}

/// Keep only the origin and path before writing a URL to the webhook log. The
/// log is returned by the API, so userinfo and query values must not become
/// readable secrets.
fn printable_url(value: &str) -> String {
    match Url::parse(value) {
        Ok(mut url) => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        // A legacy or corrupt row can fail to parse. Do not fall back to the raw
        // value: it may carry a query token or userinfo.
        Err(_) => {
            let without_query = value.split(['?', '#']).next().unwrap_or_default();
            let without_userinfo = without_query
                .split_once("://")
                .map(|(scheme, rest)| match rest.rsplit_once('@') {
                    Some((_, host)) => format!("{scheme}://{host}"),
                    None => without_query.to_owned(),
                })
                .unwrap_or_else(|| without_query.to_owned());
            without_userinfo
        }
    }
}

fn user_agent(env: &Env) -> String {
    let email = env
        .var("_APP_EMAIL_SECURITY")
        .or_else(|_| env.var("_APP_SYSTEM_SECURITY_EMAIL_ADDRESS"))
        .map(|value| value.to_string())
        .unwrap_or_default();
    format!("Appwrite-Server v{API_VERSION}. Please report abuse at {email}")
}

fn signature(secret: &str, url: &str, payload: &str) -> String {
    // HMAC-SHA1, as the reference signs `url + body` with the webhook key.
    let mut key = [0_u8; 64];
    if secret.len() > key.len() {
        key[..20].copy_from_slice(&Sha1::digest(secret.as_bytes()));
    } else {
        key[..secret.len()].copy_from_slice(secret.as_bytes());
    }
    let mut inner = Sha1::new();
    inner.update(key.iter().map(|byte| byte ^ 0x36).collect::<Vec<_>>());
    inner.update(url.as_bytes());
    inner.update(payload.as_bytes());
    let inner = inner.finalize();
    let mut outer = Sha1::new();
    outer.update(key.iter().map(|byte| byte ^ 0x5c).collect::<Vec<_>>());
    outer.update(inner);
    BASE64.encode(outer.finalize())
}

fn strip_controls(value: &str) -> String {
    value.chars().filter(|character| !character.is_control()).collect()
}

fn truncate(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn events_header(names: &[String]) -> String {
    let mut header = String::new();
    for name in names {
        let separator = usize::from(!header.is_empty());
        if header.len() + separator + name.len() > EVENTS_HEADER_LIMIT {
            break;
        }
        if separator == 1 {
            header.push(',');
        }
        header.push_str(name);
    }
    header
}

fn failure_log(url: &str, events: &str, outcome: &Outcome) -> String {
    let mut log = String::new();
    log.push_str(&format!("URL: {url}\n"));
    log.push_str("Method: POST\n");
    match outcome {
        Outcome::Delivered { .. } => (),
        Outcome::Failed { status: Some(status), response_body, .. } => {
            log.push_str(&format!("Status code: {status}\n"));
            log.push_str("Body: \n");
            log.push_str(&truncate(response_body, LOG_LIMIT));
            log.push('\n');
        }
        Outcome::Failed { error, .. } => {
            log.push_str(&format!("Client Error: {error}\n"));
            log.push_str(&format!("Events: {events}\n"));
        }
    }
    truncate(&log, LOG_LIMIT)
}

fn transport_failure() -> Outcome {
    Outcome::Failed { status: None, error: "Transport error".to_owned(), response_body: String::new() }
}

fn delivery_id(delivery: &Claimed) -> String {
    format!("{}-{}", delivery.outbox_id, delivery.webhook_id)
}

async fn claim(db: &D1Database, project: Option<&str>) -> Result<Option<Claimed>> {
    let now = now_ms().to_string();
    let lease = (now_ms() + CLAIM_LEASE_MS).to_string();
    let project_binding = project.map_or(D1Type::Null, D1Type::Text);
    Ok(db
        .prepare(
            "UPDATE platform_webhook_deliveries
             SET status = 'sending', next_attempt_at_ms = CAST(?2 AS INTEGER),
                 claim_token = lower(hex(randomblob(16)))
             WHERE id = (
                 SELECT id FROM platform_webhook_deliveries
                 WHERE next_attempt_at_ms <= CAST(?1 AS INTEGER)
                   AND (status = 'pending' OR (status = 'sending' AND next_attempt_at_ms <= CAST(?1 AS INTEGER)))
                   AND (?3 IS NULL OR project_id = ?3)
                 ORDER BY id LIMIT 1
             )
             RETURNING id, project_id, webhook_id, outbox_id, event, payload, actor_id, attempts, claim_token",
        )
        .bind_refs([D1Type::Text(&now), D1Type::Text(&lease), project_binding].iter())?
        .all()
        .await?
        .results::<Claimed>()?
        .into_iter()
        .next())
}

/// Drain a bounded batch of due deliveries. `project` restricts the pass to one
/// project; `None` lets the scheduler process every tenant. The scheduler calls
/// this once per cron invocation; the request path never sends webhooks.
pub(crate) async fn drain(env: &Env, project: Option<&str>) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let started = now_ms();
    let mut delivered = 0;
    let mut variants: HashMap<(String, String), Vec<String>> = HashMap::new();
    for _ in 0..BATCH {
        // Leave enough wall time for the scheduler's other work when a slow
        // receiver consumed the delivery timeout.
        if now_ms() - started >= BUDGET_MS {
            break;
        }
        let Some(delivery) = claim(&db, project).await? else { break };
        match step(env, &db, &delivery, &mut variants).await {
            Ok(()) => delivered += 1,
            Err(error) => {
                // The claimed row is leased; a later pass retries it. Log no
                // payload, URL credentials, password, or signing key.
                worker::console_error!(
                    "Failed to process webhook delivery {} for project {}: {}",
                    delivery.id,
                    delivery.project_id,
                    error
                );
            }
        }
    }
    prune(&db).await?;
    Ok(delivered)
}

async fn prune(db: &D1Database) -> Result<()> {
    let now = now_ms();
    let cutoff = (now - RETENTION_MS).to_string();
    db.prepare(
        "DELETE FROM platform_webhook_deliveries
         WHERE status IN ('delivered', 'failed', 'skipped') AND created_at_ms < CAST(?1 AS INTEGER)",
    )
    .bind_refs([D1Type::Text(&cutoff)].iter())?
    .run()
    .await?;
    // Pending rows whose webhook never recovers must not retain event payloads
    // forever. The scheduler logs the batch it expires rather than dropping it
    // silently.
    let expired_cutoff = (now - PENDING_RETENTION_MS).to_string();
    let expired = db
        .prepare(
            "SELECT count(*) AS total FROM platform_webhook_deliveries
             WHERE status IN ('pending', 'sending') AND created_at_ms < CAST(?1 AS INTEGER)",
        )
        .bind_refs([D1Type::Text(&expired_cutoff)].iter())?
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0);
    if expired > 0 {
        worker::console_warn!("Expiring {expired} webhook deliveries past the pending retention window");
        db.prepare(
            "DELETE FROM platform_webhook_deliveries
             WHERE status IN ('pending', 'sending') AND created_at_ms < CAST(?1 AS INTEGER)",
        )
        .bind_refs([D1Type::Text(&expired_cutoff)].iter())?
        .run()
        .await?;
    }
    Ok(())
}

async fn step(
    env: &Env,
    db: &D1Database,
    delivery: &Claimed,
    cache: &mut HashMap<(String, String), Vec<String>>,
) -> Result<()> {
    let webhook = db
        .prepare(
            "SELECT id, name, url, events, enabled, http_user, http_pass, secret
             FROM platform_webhooks WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs([delivery.project_id.as_str(), delivery.webhook_id.as_str()].map(D1Type::Text).iter())?
        .first::<Stored>(None)
        .await?;

    let Some(webhook) = webhook else {
        // Deleted after the event was queued, or the project was removed.
        return settle_skipped(db, delivery, "webhook no longer exists").await;
    };
    if webhook.enabled == 0 {
        return settle_skipped(db, delivery, "webhook is disabled").await;
    }

    let events: Vec<String> = serde_json::from_str(&webhook.events).unwrap_or_default();
    // Alias generation depends on the project's database type, so the cached
    // names must be keyed by project as well as event.
    let key = (delivery.project_id.clone(), delivery.event.clone());
    let names = match cache.get(&key) {
        Some(names) => names.clone(),
        None => {
            let names = catalogue::variants(db, &delivery.project_id, &delivery.event).await?;
            cache.insert(key, names.clone());
            names
        }
    };
    if !catalogue::matches(&events, &names) {
        return settle_skipped(db, delivery, "event is not subscribed").await;
    }

    if !url::deliverable(env, &webhook.url) {
        return failure(
            env,
            db,
            delivery,
            &webhook,
            &Outcome::Failed {
                status: None,
                error: "Destination host is not a public webhook endpoint".to_owned(),
                response_body: String::new(),
            },
            &names,
        )
        .await;
    }

    let secret = match open_secret(env, &delivery.project_id, &webhook.id, SECRET_PURPOSE, &webhook.secret) {
        Ok(Some(secret)) => secret,
        Ok(None) => {
            return failure(
                env,
                db,
                delivery,
                &webhook,
                &Outcome::Failed {
                    status: None,
                    error: "Webhook signing key is unavailable".to_owned(),
                    response_body: String::new(),
                },
                &names,
            )
            .await;
        }
        Err(_) => {
            return failure(
                env,
                db,
                delivery,
                &webhook,
                &Outcome::Failed {
                    status: None,
                    error: "Webhook signing key could not be opened".to_owned(),
                    response_body: String::new(),
                },
                &names,
            )
            .await;
        }
    };
    let password = match open_secret(env, &delivery.project_id, &webhook.id, PASSWORD_PURPOSE, &webhook.http_pass) {
        Ok(password) => password,
        Err(_) => {
            return failure(
                env,
                db,
                delivery,
                &webhook,
                &Outcome::Failed {
                    status: None,
                    error: "Webhook HTTP password could not be opened".to_owned(),
                    response_body: String::new(),
                },
                &names,
            )
            .await;
        }
    };

    let events_header = events_header(&names);
    let signature = signature(&secret, &webhook.url, &delivery.payload);

    let headers = Headers::new();
    let mut init = RequestInit::new();
    let outcome = async {
        headers.set("Content-Type", "application/json; charset=UTF-8")?;
        headers.set("User-Agent", &user_agent(env))?;
        headers.set("X-Appwrite-Webhook-Id", &webhook.id)?;
        headers.set("X-Appwrite-Webhook-Delivery-Id", &delivery_id(delivery))?;
        headers.set("X-Appwrite-Webhook-Events", &events_header)?;
        headers.set("X-Appwrite-Webhook-Name", &strip_controls(&webhook.name))?;
        headers.set("X-Appwrite-Webhook-User-Id", &delivery.actor_id)?;
        headers.set("X-Appwrite-Webhook-Project-Id", &delivery.project_id)?;
        headers.set("X-Appwrite-Webhook-Signature", &signature)?;
        if let (false, Some(password)) = (webhook.http_user.is_empty(), password.as_deref()) {
            headers.set(
                "Authorization",
                &format!("Basic {}", BASE64.encode(format!("{}:{password}", webhook.http_user))),
            )?;
        }
        init.with_method(Method::Post).with_headers(headers).with_redirect(RequestRedirect::Manual);
        init.with_body(Some(worker::wasm_bindgen::JsValue::from_str(&delivery.payload)));
        let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(timeout_ms(env)).into();
        let mut response =
            Fetch::Request(Request::new_with_init(&webhook.url, &init)?).send_with_signal(&signal).await?;
        let status = response.status_code();
        if status >= 300 {
            let mut body = Vec::new();
            if let Ok(mut stream) = response.stream() {
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                        return Ok::<Outcome, worker::Error>(Outcome::Failed {
                            status: Some(status),
                            error: String::new(),
                            response_body: "Maximum response size exceeded".to_owned(),
                        });
                    }
                    body.extend_from_slice(&chunk);
                }
            }
            return Ok(Outcome::Failed {
                status: Some(status),
                error: String::new(),
                response_body: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        Ok(Outcome::Delivered { status })
    }
    .await
    .unwrap_or_else(|_| transport_failure());

    match outcome {
        Outcome::Delivered { status } => {
            let stamp = now_ms().to_string();
            let status = status.to_string();
            let id = delivery.id.to_string();
            let delivery_args =
                [D1Type::Text(&id), D1Type::Text(&status), D1Type::Text(&stamp), D1Type::Text(&delivery.claim_token)];
            let result = db
                .prepare(
                    "UPDATE platform_webhook_deliveries
                     SET status='delivered', attempts=attempts+1, response_status=CAST(?2 AS INTEGER),
                         error='', delivered_at_ms=CAST(?3 AS INTEGER), next_attempt_at_ms=CAST(?3 AS INTEGER)
                     WHERE id=CAST(?1 AS INTEGER) AND claim_token=?4 AND status='sending'",
                )
                .bind_refs(delivery_args.iter())?
                .run()
                .await?;
            if result.meta()?.and_then(|meta| meta.changes).unwrap_or(0) == 0 {
                // A newer claim owns this row now, or the row was settled
                // between the fetch and this completion.
                return Ok(());
            }
            let webhook_args = [D1Type::Text(&delivery.project_id), D1Type::Text(&webhook.id)];
            db.prepare(
                "UPDATE platform_webhooks SET attempts=0
                 WHERE project_id=?1 AND id=?2 AND attempts<>0",
            )
            .bind_refs(webhook_args.iter())?
            .run()
            .await?;
            Ok(())
        }
        outcome => failure(env, db, delivery, &webhook, &outcome, &names).await,
    }
}

async fn settle_skipped(db: &D1Database, delivery: &Claimed, reason: &str) -> Result<()> {
    // A late worker must not settle a row another claim now owns.
    db.prepare(
        "UPDATE platform_webhook_deliveries
         SET status='skipped', error=?2, next_attempt_at_ms=CAST(?3 AS INTEGER)
         WHERE id=CAST(?1 AS INTEGER) AND claim_token=?4 AND status='sending'",
    )
    .bind_refs(
        [
            D1Type::Text(&delivery.id.to_string()),
            D1Type::Text(reason),
            D1Type::Text(&now_ms().to_string()),
            D1Type::Text(&delivery.claim_token),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

async fn failure(
    env: &Env,
    db: &D1Database,
    delivery: &Claimed,
    webhook: &Stored,
    outcome: &Outcome,
    names: &[String],
) -> Result<()> {
    let attempts = delivery.attempts + 1;
    let limit = threshold(env);
    let paused = attempts >= limit;
    let now = now_ms();
    let next = if paused { now + 24 * 60 * 60 * 1000 } else { now + backoff_ms(env, attempts) };
    let status = if paused { "failed" } else { "pending" };
    let response_status = match outcome {
        Outcome::Failed { status: Some(status), .. } => status.to_string(),
        _ => String::new(),
    };
    let log = failure_log(&printable_url(&webhook.url), &names.join(","), outcome);
    let stamp = crate::account::iso(now)?;
    let delivery_status = status.to_owned();
    let result = db
        .prepare(
            "UPDATE platform_webhook_deliveries
             SET status=?2, attempts=attempts+1,
                 response_status=CASE WHEN ?3='' THEN NULL ELSE CAST(?3 AS INTEGER) END,
                 error=?4, next_attempt_at_ms=CAST(?5 AS INTEGER)
             WHERE id=CAST(?1 AS INTEGER) AND claim_token=?6 AND status='sending'",
        )
        .bind_refs(
            [
                D1Type::Text(&delivery.id.to_string()),
                D1Type::Text(&delivery_status),
                D1Type::Text(&response_status),
                D1Type::Text(&log),
                D1Type::Text(&next.to_string()),
                D1Type::Text(&delivery.claim_token),
            ]
            .iter(),
        )?
        .run()
        .await?;
    if result.meta()?.and_then(|meta| meta.changes).unwrap_or(0) == 0 {
        // A late worker must not bump attempts, rewrite the shared log, pause
        // the webhook, or enqueue a stale pause event.
        return Ok(());
    }
    db.prepare(
        "UPDATE platform_webhooks
         SET attempts=attempts+1, logs=?3, updated_at=?4
         WHERE project_id=?1 AND id=?2",
    )
    .bind_refs(
        [D1Type::Text(&delivery.project_id), D1Type::Text(&webhook.id), D1Type::Text(&log), D1Type::Text(&stamp)]
            .iter(),
    )?
    .run()
    .await?;
    if paused {
        // Claim the pause exactly once. A later failure, or a concurrent one,
        // leaves a webhook that was already disabled alone and does not emit a
        // second update event. `attempts >= limit` also keeps a manual retry
        // that reset the counter from being paused by a stale outcome.
        #[derive(Deserialize)]
        struct Paused {
            attempts: i64,
        }
        let Some(disabled) = db
            .prepare(
                "UPDATE platform_webhooks SET enabled=0
                 WHERE project_id=?1 AND id=?2 AND enabled=1 AND attempts>=?3
                 RETURNING attempts",
            )
            .bind_refs(
                [
                    D1Type::Text(&delivery.project_id),
                    D1Type::Text(&webhook.id),
                    D1Type::Integer(i32::try_from(limit).unwrap_or(i32::MAX)),
                ]
                .iter(),
            )?
            .all()
            .await?
            .results::<Paused>()?
            .into_iter()
            .next()
        else {
            return Ok(());
        };
        let payload = json!({
            "$id": webhook.id,
            "enabled": false,
            "attempts": disabled.attempts,
            "logs": log,
        })
        .to_string();
        let event = format!("webhooks.{}.update", webhook.id);
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,'',?2,'webhooks.update',?3,?4,?5",
        )
        .bind_refs(
            [
                D1Type::Text(&delivery.project_id),
                D1Type::Text(&event),
                D1Type::Text(&format!("webhook/{}", webhook.id)),
                D1Type::Text(&payload),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?
        .run()
        .await?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::{backoff_from, events_header, failure_log, printable_url, signature, transport_failure};

    #[test]
    fn transport_errors_are_categorized_without_internal_detail() {
        let log = failure_log("https://example.com/hook", "users.*.create", &transport_failure());
        assert!(log.contains("Client Error: Transport error"));
        assert!(!log.contains("connection"));
    }

    #[test]
    fn signs_url_and_body_with_hmac_sha1() {
        assert_eq!(
            signature("delivery-secret-key", "http://request-catcher-webhook:5000/hook", "{\"a\":1}"),
            "yFLLJPgkGKLkTkVlqQoBP43Jkqc="
        );
    }

    #[test]
    fn retry_delay_doubles_and_is_capped() {
        assert_eq!(backoff_from(1_000, 1), 2_000);
        assert_eq!(backoff_from(1_000, 2), 4_000);
        // The exponent stops at 10: 1 s * 2^10, then no further doubling.
        assert_eq!(backoff_from(1_000, 10), 1_024_000);
        assert_eq!(backoff_from(1_000, 50), 1_024_000);
        assert_eq!(backoff_from(1_000, 0), 2_000);
        // A larger base reaches the one-hour cap.
        assert_eq!(backoff_from(10_000, 10), 60 * 60 * 1_000);
        assert_eq!(backoff_from(50, 3), 400);
    }

    #[test]
    fn event_header_stays_inside_the_limit() {
        let names: Vec<String> = (0..100).map(|index| format!("users.user-{index}.create")).collect();
        let header = events_header(&names);
        assert!(header.len() <= 8 * 1024);
        assert!(header.starts_with("users.user-0.create"));
        let many: Vec<String> = (0..200).map(|index| format!("users.{}", "a".repeat(64))).collect::<Vec<_>>();
        assert!(events_header(&many).len() <= 8 * 1024);
        assert_eq!(events_header(&[]), "");
    }

    #[test]
    fn printable_url_hides_credentials_and_query() {
        assert_eq!(
            printable_url("https://user:pass@example.com/hook?token=secret#fragment"),
            "https://example.com/hook"
        );
        assert_eq!(printable_url("not a url?token=secret"), "not a url");
        assert_eq!(printable_url("https://user:pass@example.com/hook"), "https://example.com/hook");
    }
}
