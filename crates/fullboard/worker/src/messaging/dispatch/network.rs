//! Network delivery for queued email, SMS and push messages.
//!
//! The planner writes one recipient row per addressed destination and marks it
//! `pending`. This module drains those rows through the configured provider
//! adapters and records one of two terminal states on each row:
//!
//! - `recorded`: the provider accepted the request. The provider message id, when
//!   it exposes one, is stored as a JSON receipt in `mqtt_error`. The column
//!   predates the network adapters; readers only surface it for `failed` rows, so
//!   a receipt never appears as a delivery error.
//! - `failed`: the provider refused the request, the provider is unavailable, or
//!   the adapter is not implemented in this Worker. The error text is the same
//!   reference wording the message's `deliveryErrors` uses.
//!
//! Retries mirror `retrySend()` in the reference worker: only transient failures
//! (throttling, rate limits, timeouts, 5xx, transport failures) are retried, with
//! exponential backoff, and every attempt is scoped to recipients that are still
//! pending. Permanent refusals and unsupported adapters are terminal on the
//! first answer.
//!
//! A ready plan carries a short lease in `cursor` while one consumer works on it,
//! so duplicate queue deliveries cannot send the same recipients twice. A crash
//! leaves the lease to expire; the next Cron wake resumes from the still-pending
//! rows. This is the same at-least-once boundary as the reference: a crash after
//! the provider accepted but before the row was written can repeat a send, which
//! is why adapters that support provider-side idempotency receive a stable key.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
    wasm_bindgen::JsCast,
};

use crate::{identifiers, messaging::providers::{Selection, delivery::{self, Failure, Message}}, origin};

use super::{NOW_MS, Wake};

const PAGE: usize = 8;
const MAX_ATTEMPTS: u32 = 5;
const LEASE_MS: i64 = 120_000;
const DEFAULT_RETRY_DELAY_MS: u64 = 1_000;
const MAX_ERROR_CHARS: usize = 512;
const INSTANCE: &str = "(project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER))";

const SOURCE: &str = "WITH job AS (
    SELECT p.default_provider_id,p.default_provider_sequence,m.provider_type,m.data
    FROM platform_messaging_delivery_plans p
    JOIN platform_messaging_messages m
      ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
    WHERE (p.project_id,p.message_id,p.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
      AND p.phase='ready' AND m.status='processing'
)
SELECT r.delivery_key,r.kind,r.destination,r.mode,j.provider_type,j.data,
       coalesce(tp.id,dp.id) AS provider_id,
       CAST(coalesce(tp.sequence,dp.sequence) AS TEXT) AS provider_sequence,
       coalesce(tp.provider,dp.provider) AS provider,
       coalesce(tp.channel,dp.channel) AS channel,
       coalesce(tp.options,dp.options) AS options,
       coalesce(tp.sealed_credentials,dp.sealed_credentials) AS sealed
FROM platform_messaging_delivery_recipients r
JOIN job j ON (j.project_id,j.message_id,j.message_sequence)=(r.project_id,r.message_id,r.message_sequence)
LEFT JOIN platform_messaging_provider_catalog tp
  ON (tp.project_id,tp.id,tp.sequence)=(r.project_id,r.provider_id,r.provider_sequence)
 AND tp.enabled=1 AND tp.channel=j.provider_type
LEFT JOIN platform_messaging_provider_catalog dp
  ON (dp.project_id,dp.id,dp.sequence)=(r.project_id,j.default_provider_id,j.default_provider_sequence)
 AND dp.enabled=1 AND dp.channel=j.provider_type
WHERE (r.project_id,r.message_id,r.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
  AND r.kind IN ('email','target') AND r.mode IN ('full','wake') AND r.mqtt_state='pending'
ORDER BY r.delivery_key LIMIT 8";

#[derive(Deserialize)]
struct Row {
    delivery_key: String,
    destination: String,
    mode: String,
    provider_id: Option<String>,
    provider: Option<String>,
    channel: Option<String>,
    options: Option<String>,
    sealed: Option<String>,
    data: String,
    provider_type: String,
}

struct Content {
    subject: String,
    content: String,
    html: bool,
    reply_to: Option<String>,
    reply_to_name: Option<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    push: Option<Map<String, Value>>,
    attachments: bool,
}

impl Content {
    fn parse(data: &Value) -> Self {
        let data = data.as_object().cloned().unwrap_or_default();
        let text = |key: &str| {
            data.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned)
        };
        let ids = |key: &str| {
            data.get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default()
        };
        let attachments =
            data.get("attachments").and_then(Value::as_array).is_some_and(|items| !items.is_empty());
        Self {
            subject: text("subject").unwrap_or_default(),
            content: text("content").unwrap_or_default(),
            html: data.get("html").and_then(Value::as_bool).unwrap_or(false),
            reply_to: text("replyToEmail"),
            reply_to_name: text("replyToName"),
            cc: ids("cc"),
            bcc: ids("bcc"),
            push: Some(data),
            attachments,
        }
    }
}

#[derive(Deserialize)]
struct Identifier {
    identifier: String,
}

pub(super) async fn record(env: &Env, db: &D1Database, wake: &Wake) -> Result<bool> {
    let Some(lease) = claim(db, wake).await? else { return Ok(false) };
    let outcome = deliver(env, db, wake, &lease).await;
    let released = release(db, wake, &lease).await;
    match (outcome, released) {
        (Ok(page), Ok(())) => Ok(page),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

async fn claim(db: &D1Database, wake: &Wake) -> Result<Option<String>> {
    let lease = identifiers::unique()?;
    db.prepare(format!(
        "UPDATE platform_messaging_delivery_plans SET cursor=?4,touched_at_ms={NOW_MS}
         WHERE (project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND phase='ready'
           AND (cursor='' OR touched_at_ms<{NOW_MS}-{LEASE_MS})
           AND EXISTS (
             SELECT 1 FROM platform_messaging_messages m
             WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND m.status='processing'
           )
         RETURNING cursor"
    ))
    .bind_refs(wake.args().iter().chain([&D1Type::Text(&lease)]))?
    .first::<String>(Some("cursor"))
    .await
}

async fn release(db: &D1Database, wake: &Wake, lease: &str) -> Result<()> {
    db.prepare(format!(
        "UPDATE platform_messaging_delivery_plans SET cursor='',touched_at_ms={NOW_MS}
         WHERE (project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND phase='ready' AND cursor=?4"
    ))
    .bind_refs(wake.args().iter().chain([&D1Type::Text(lease)]))?
    .run()
    .await?;
    Ok(())
}

async fn deliver(env: &Env, db: &D1Database, wake: &Wake, lease: &str) -> Result<bool> {
    let rows = db
        .prepare(SOURCE)
        .bind_refs(wake.args().iter())?
        .all()
        .await?
        .results::<Row>()?;
    if rows.is_empty() {
        return Ok(false);
    }
    let content = Content::parse(&serde_json::from_str(&rows[0].data)?);
    let cc = identifiers(db, &wake.project_id, &content.cc).await?;
    let bcc = identifiers(db, &wake.project_id, &content.bcc).await?;
    let content = Content { cc, bcc, ..content };

    let results = futures_util::future::join_all(
        rows.iter().map(|row| send(env, &wake.project_id, &wake.message_id, row, &content)),
    )
    .await;

    let mut statements = Vec::with_capacity(rows.len());
    for (row, result) in rows.iter().zip(results) {
        let (state, error) = match result {
            Ok(receipt) => (
                "recorded",
                receipt.map(|id| receipt_json(row.provider.as_deref().unwrap_or(""), &id)),
            ),
            Err(failure) => {
                let message = truncate(failure.message());
                worker::console_error!(
                    "Messaging delivery to {} through {} failed: {}",
                    row.destination,
                    row.provider.as_deref().unwrap_or("unknown"),
                    message
                );
                ("failed", Some(message))
            }
        };
        let error = error.as_deref().map_or(D1Type::Null, D1Type::Text);
        statements.push(
            db.prepare(format!(
                "UPDATE platform_messaging_delivery_recipients SET mqtt_state=?5,mqtt_error=?6
                 WHERE (project_id,message_id,message_sequence,delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4)
                   AND mqtt_state='pending'
                   AND EXISTS (
                     SELECT 1 FROM platform_messaging_delivery_plans
                     WHERE {INSTANCE} AND phase='ready' AND cursor=?7
                   )
                   AND EXISTS (
                     SELECT 1 FROM platform_messaging_messages m
                     WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND m.status='processing'
                   )"
            ))
            .bind_refs(
                wake.args()
                    .iter()
                    .chain([&D1Type::Text(&row.delivery_key), &D1Type::Text(state), &error, &D1Type::Text(lease)]),
            )?,
        );
    }
    db.batch(statements).await?;
    Ok(rows.len() == PAGE)
}

async fn send(
    env: &Env,
    project: &str,
    message_id: &str,
    row: &Row,
    content: &Content,
) -> std::result::Result<Option<String>, Failure> {
    if content.attachments && row.provider_type == "email" {
        return Err(Failure::Unsupported(
            "Email attachments are not implemented in this worker.".into(),
        ));
    }
    let (Some(id), Some(provider), Some(channel)) =
        (row.provider_id.as_deref(), row.provider.as_deref(), row.channel.as_deref())
    else {
        return Err(Failure::Permanent("No enabled provider found.".into()));
    };
    if channel != row.provider_type {
        return Err(Failure::Permanent(
            "Provider with the requested ID is of the incorrect type.".into(),
        ));
    }
    if row.mode == "wake" {
        // Wake signals share the adapter path but never count toward the message result.
        worker::console_log!("Sending a push wake signal to {}", row.destination);
    }
    let selection = Selection::parse(
        id.to_owned(),
        provider.to_owned(),
        channel.to_owned(),
        row.options.as_deref().unwrap_or("{}"),
        row.sealed.clone(),
    )
    .map_err(|_| Failure::Permanent("The provider configuration is invalid.".into()))?;
    let credentials = selection
        .credentials(env, project)
        .map_err(|_| Failure::Permanent("The provider credentials are unavailable.".into()))?;
    let reply_to = selection.reply_to(content.reply_to.as_deref(), content.reply_to_name.as_deref());
    let idempotency = delivery::idempotency(message_id, &row.delivery_key);
    let message = Message {
        to: &row.destination,
        subject: &content.subject,
        content: &content.content,
        html: content.html,
        cc: content.cc.clone(),
        bcc: content.bcc.clone(),
        reply_to: reply_to.as_deref(),
        push: content.push.as_ref(),
        idempotency_key: Some(&idempotency),
    };

    let mut attempt = 1;
    loop {
        match delivery::send(env, &selection, &credentials, &message).await {
            Ok(receipt) => return Ok(receipt),
            // A transient failure is the provider or transport not answering: the row stays
            // pending and the same recipient is retried, never the whole page.
            Err(Failure::Transient(error)) if attempt < MAX_ATTEMPTS => {
                retry(env, &row.destination, &selection.provider, attempt, &error).await;
                attempt += 1;
            }
            // The adapters map a 4xx answer to a permanent refusal, but the reference also
            // retries a client answer whose wording says the request was throttled, rate
            // limited or refused by a quota. Reclassify only that narrow vocabulary; an
            // invalid recipient or a malformed request stays terminal on the first answer.
            Err(Failure::Permanent(error)) if attempt < MAX_ATTEMPTS && retryable(&error) => {
                retry(env, &row.destination, &selection.provider, attempt, &error).await;
                attempt += 1;
            }
            Err(failure) => return Err(failure),
        }
    }
}

async fn retry(env: &Env, destination: &str, provider: &str, attempt: u32, error: &str) {
    worker::console_error!(
        "Messaging delivery to {destination} through {provider} failed (attempt {attempt}): {error}"
    );
    pause(retry_delay_ms(env) * (1 << (attempt - 1))).await;
}

/// The reference `retrySend()` retry vocabulary. A provider answer outside this
/// narrow list is terminal, so an invalid recipient is never retried.
fn retryable(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "throttl",
        "rate exceeded",
        "rate limit",
        "too many requests",
        "429",
        "quota",
        "service unavailable",
        "503",
        "timed out",
        "timeout",
        "temporarily",
    ]
    .iter()
    .any(|pattern| error.contains(pattern))
}

async fn identifiers(db: &D1Database, project: &str, ids: &[String]) -> Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(ids)?;
    let rows = db
        .prepare(
            "SELECT identifier FROM platform_messaging_targets
             WHERE project_id=?1 AND id IN (SELECT value FROM json_each(?2))",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&ids)])?
        .all()
        .await?
        .results::<Identifier>()?;
    Ok(rows.into_iter().map(|row| row.identifier).filter(|value| !value.is_empty()).collect())
}

fn receipt_json(provider: &str, id: &str) -> String {
    json!({"provider": provider, "id": id}).to_string()
}

fn truncate(value: &str) -> String {
    value.chars().take(MAX_ERROR_CHARS).collect()
}

fn retry_delay_ms(env: &Env) -> u64 {
    origin::variable(env, "_APP_MESSAGING_DELIVERY_RETRY_MS")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_RETRY_DELAY_MS)
        .min(30_000)
}

/// Waits between provider attempts. `worker::Delay` asserts that `setTimeout`
/// returns a number, which Miniflare's Node-backed global does not (it returns a
/// Timeout object), so the timer handle is ignored here.
async fn pause(milliseconds: u64) {
    if milliseconds == 0 {
        return;
    }
    let promise = worker::js_sys::Promise::new(&mut |resolve, _reject| {
        let global = worker::js_sys::global();
        let timer = worker::js_sys::Reflect::get(&global, &worker::wasm_bindgen::JsValue::from_str("setTimeout"))
            .ok()
            .and_then(|timer| timer.dyn_into::<worker::js_sys::Function>().ok());
        match timer {
            Some(timer) => {
                let milliseconds = worker::wasm_bindgen::JsValue::from_f64(milliseconds as f64);
                let _ = timer.call2(&global, resolve.as_ref(), &milliseconds);
            }
            None => {
                let _ = resolve.call0(&worker::wasm_bindgen::JsValue::NULL);
            }
        }
    });
    let _ = worker::wasm_bindgen_futures::JsFuture::from(promise).await;
}

