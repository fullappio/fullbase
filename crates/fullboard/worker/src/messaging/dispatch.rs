mod mqtt;
mod network;
mod recipients;

use serde::{Deserialize, Serialize};
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
};

use crate::events;
pub(crate) use mqtt::prune as prune_push_ledger;

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const NEXT_CRON_WINDOW_MS: i64 = 65_000;
const STAMP: &str = "strftime('%Y-%m-%dT%H:%M:%f+00:00','now')";
const PAGES_PER_WAKE: u8 = 4;

// Delivery outcomes keep the reference worker's three-way provider classification:
//
// - `pending`: the durable row is still waiting and a later wake retries it. Only transport
//   failures (a thrown D1/binding error) and a wake that lost its race to another consumer
//   stay here; neither can duplicate a publication because `platform_messaging_mqtt_publications`
//   is unique per message generation and delivery key, and its insert also refuses a second
//   publication for the same wire topic.
// - `failed`: an explicit refusal (invalid destination, missing topic or user, reserved-name
//   collision, unavailable provider) is terminal for that recipient.
// - `uncertain`: an acknowledgement may have been lost after the provider accepted the work.
//   The native path never writes a terminal uncertain state: the publication row is committed
//   atomically with the recipient result, so a crash leaves the recipient `pending` and the
//   retry observes the existing publication and resolves it to `recorded` instead of publishing
//   again. A publication that disappears before finalization (retention or a topic delete) is
//   counted as missing evidence, never as a delivery.
//
// Network adapters (`network.rs`) reuse the same three outcomes: only transport failures,
// throttling, rate limits, quota refusals, timeouts and 5xx answers stay pending long enough
// to retry; an explicit refusal or an adapter this Worker does not implement is terminal.
// Every queued recipient reaches `recorded` or `failed`, and the message reaches
// `sent`/`failed` only once the MQTT publication evidence and the network rows agree.

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Wake {
    project_id: String,
    message_id: String,
    message_sequence: String,
}

impl Wake {
    fn args(&self) -> [D1Type<'_>; 3] {
        [&self.project_id, &self.message_id, &self.message_sequence].map(|value| D1Type::Text(value))
    }
}

pub(crate) async fn announce(env: &Env, project: Option<&str>) -> Result<()> {
    #[derive(Deserialize)]
    struct Announcement {
        #[serde(flatten)]
        wake: Wake,
        delay_seconds: u32,
    }

    let db = env.d1("PLATFORM")?;
    let due = format!(
        "SELECT project_id,id AS message_id,CAST(sequence AS TEXT) AS message_sequence,
                max(0,(dispatch_due_at_ms-{NOW_MS}+999)/1000) AS delay_seconds
         FROM platform_messaging_messages
         WHERE dispatch_due_at_ms<={NOW_MS}+{NEXT_CRON_WINDOW_MS} AND status IN ('processing','scheduled')
         {} ORDER BY dispatch_due_at_ms,project_id,id LIMIT 32",
        if project.is_some() { "AND project_id=?1" } else { "" }
    );
    let due = db.prepare(due);
    let due = if let Some(project) = project { due.bind_refs([&D1Type::Text(project)])? } else { due };
    let mut wakes: Vec<_> =
        due.all().await?.results::<Announcement>()?.into_iter().map(|row| (row.wake, row.delay_seconds)).collect();
    if project.is_none() {
        let pending = db
            .prepare(
                "SELECT p.project_id,p.message_id,CAST(p.message_sequence AS TEXT) AS message_sequence
             FROM platform_messaging_delivery_plans p
             JOIN platform_messaging_messages m
               ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
             WHERE p.phase NOT IN ('ready','failed') AND m.status='processing'
             ORDER BY p.touched_at_ms,p.project_id,p.message_id LIMIT 32",
            )
            .all()
            .await?
            .results::<Wake>()?;
        wakes.extend(pending.into_iter().map(|wake| (wake, 0)));
        // A ready plan stays announced until its message is terminal. The consumer
        // leases the plan, drains one page of MQTT and network recipients, and the
        // finalizer needs a wake to run even when the last page found no pending
        // row (for example after a crash between the send and the summary write).
        let ready = db
            .prepare(
                "SELECT p.project_id,p.message_id,CAST(p.message_sequence AS TEXT) AS message_sequence
                 FROM platform_messaging_delivery_plans p
                 JOIN platform_messaging_messages m
                   ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
                 WHERE p.phase='ready' AND m.status='processing'
                 ORDER BY p.touched_at_ms,p.project_id,p.message_id LIMIT 32",
            )
            .all()
            .await?
            .results::<Wake>()?;
        wakes.extend(ready.into_iter().map(|wake| (wake, 0)));
    }
    events::send_message_plans(env, wakes).await
}

pub(crate) async fn consume(env: &Env, db: &D1Database, wake: &Wake) -> Result<()> {
    claim(db, wake).await?;
    for _ in 0..PAGES_PER_WAKE {
        if recipients::advance(db, wake).await? {
            continue;
        }
        let mqtt_pending = mqtt::record(db, wake).await?;
        let network_pending = network::record(env, db, wake).await?;
        if mqtt_pending || network_pending {
            return events::send_message_plans(env, vec![(wake.clone(), 0)]).await;
        }
        return mqtt::finish(db, wake).await;
    }
    // A failed enqueue leaves the committed cursor available to the next Cron.
    events::send_message_plans(env, vec![(wake.clone(), 0)]).await
}

async fn claim(db: &D1Database, wake: &Wake) -> Result<()> {
    let args = wake.args();
    let claim = db
        .prepare(format!(
            "INSERT INTO platform_messaging_delivery_plans
                 (project_id,message_id,message_sequence,default_provider_id,default_provider_sequence,default_provider,
                  appwrite_provider_id,appwrite_provider_sequence,touched_at_ms)
             SELECT m.project_id,m.id,m.sequence,p.id,p.sequence,p.provider,a.id,a.sequence,{NOW_MS}
             FROM platform_messaging_messages m
             LEFT JOIN platform_messaging_provider_catalog p ON p.project_id=m.project_id AND p.sequence=(
                SELECT sequence FROM platform_messaging_provider_catalog q
                WHERE q.project_id=m.project_id AND q.channel=m.provider_type AND q.enabled=1 ORDER BY sequence LIMIT 1
             )
             LEFT JOIN platform_messaging_provider_catalog a ON a.project_id=m.project_id AND a.sequence=(
                SELECT coalesce(
                    CASE WHEN p.provider='appwrite' THEN p.sequence END,
                    (SELECT sequence FROM platform_messaging_provider_catalog q WHERE q.project_id=m.project_id
                      AND q.provider='appwrite' AND q.channel='push' AND q.enabled=1 AND m.provider_type='push'
                     ORDER BY sequence LIMIT 1)
                )
             )
             WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND m.dispatch_due_at_ms<={NOW_MS} AND m.status IN ('scheduled','processing')
             ON CONFLICT(project_id,message_id,message_sequence) DO NOTHING"
        ))
        .bind_refs(args.iter())?;
    let transition = db
        .prepare(format!(
            "UPDATE platform_messaging_messages SET status='processing',dispatch_due_at_ms=NULL,
                updated_at={STAMP},revision=revision+1
             WHERE (project_id,id,sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND changes()=1"
        ))
        .bind_refs(args.iter())?;
    db.batch(vec![claim, transition]).await?;
    Ok(())
}
