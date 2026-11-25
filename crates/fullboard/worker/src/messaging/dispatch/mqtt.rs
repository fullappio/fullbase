use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{databases::valid_id, identifiers};

use super::{NOW_MS, STAMP, Wake};

const PER_WAKE: usize = 12;
const DELIVERY_ERRORS_LIMIT: usize = 100;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

const RECIPIENT: &str = "SELECT r.destination,r.kind,r.user_id,p.options FROM platform_messaging_delivery_recipients r
    JOIN platform_messaging_delivery_plans job USING (project_id,message_id,message_sequence)
    JOIN platform_messaging_messages m
      ON (m.project_id,m.id,m.sequence)=(r.project_id,r.message_id,r.message_sequence) AND m.status='processing'
    JOIN platform_messaging_provider_catalog p
      ON (p.project_id,p.id,p.sequence)=(r.project_id,r.provider_id,r.provider_sequence)
    WHERE (r.project_id,r.message_id,r.message_sequence,r.delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4)
      AND job.phase='ready' AND r.mqtt_state='pending' AND p.provider='appwrite' AND p.channel='push'";

const TOPIC: &str = "t.project_id=?1 AND t.id=?6
    AND (?7='0' OR (t.name=?5 AND EXISTS (SELECT 1 FROM platform_users u WHERE u.project_id=?1 AND u.id=?8)))";

#[derive(Deserialize)]
struct Message {
    data: String,
}

#[derive(Deserialize)]
struct Destination {
    delivery_key: String,
    destination: String,
    kind: String,
    user_id: String,
}

pub(super) async fn record(db: &D1Database, wake: &Wake) -> Result<bool> {
    let args = wake.args();
    let rows = db
        .prepare(format!(
            "SELECT r.delivery_key,r.destination,r.kind,r.user_id FROM platform_messaging_delivery_recipients r
         JOIN platform_messaging_delivery_plans job USING(project_id,message_id,message_sequence)
         WHERE (r.project_id,r.message_id,r.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
           AND job.phase='ready' AND r.mqtt_state='pending' AND r.kind IN ('mqtt-topic','mqtt-user')
         ORDER BY r.delivery_key LIMIT {PER_WAKE}"
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<Destination>()?;
    if rows.is_empty() {
        return Ok(false);
    }

    let Some(message) = db.prepare(
        "SELECT data FROM platform_messaging_messages WHERE (project_id,id,sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND status='processing'"
    ).bind_refs(args.iter())?.first::<Message>(None).await? else { return Ok(false) };

    let payload = envelope(&wake.message_id, &serde_json::from_str(&message.data)?).to_string();
    for destination in &rows {
        append(db, wake, destination, &payload).await?;
    }
    Ok(rows.len() == PER_WAKE)
}

pub(super) async fn finish(db: &D1Database, wake: &Wake) -> Result<()> {
    // Finalize the current generation once every MQTT and network recipient has a result.
    // MQTT `delivered` is counted from the publication rows, not from the recipient state: a
    // message is never `sent` without a publication that proves the broker accepted it, even if a
    // topic delete or ledger retention removed the evidence after the recipient was marked. A
    // network recipient is proven by its provider acknowledgement alone, which the adapter only
    // writes after a 2xx answer. Wake-only rows are drained but never change the result.
    db.prepare(format!(
        "WITH evidence AS (
            SELECT r.delivery_key,r.destination,r.kind,r.mode,r.mqtt_state,r.mqtt_error,
                   CASE WHEN r.kind IN ('mqtt-topic','mqtt-user') THEN
                     EXISTS (
                       SELECT 1 FROM platform_messaging_mqtt_publications o
                       WHERE (o.project_id,o.message_id,o.message_sequence,o.delivery_key)
                           =(r.project_id,r.message_id,r.message_sequence,r.delivery_key)
                     ) OR EXISTS (
                       SELECT 1 FROM platform_messaging_mqtt_publications o
                       WHERE (o.project_id,o.message_id,o.message_sequence,o.wire_topic)
                           =(r.project_id,r.message_id,r.message_sequence,r.destination)
                     )
                   ELSE 1 END AS published
            FROM platform_messaging_delivery_recipients r
            WHERE (r.project_id,r.message_id,r.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
         ), summary AS (
            SELECT
              (SELECT count(*) FROM evidence
                WHERE mode='full' AND mqtt_state='recorded' AND published
                  AND kind IN ('email','target'))
              + (SELECT count(DISTINCT destination) FROM evidence
                WHERE mode='full' AND mqtt_state='recorded' AND published
                  AND kind IN ('mqtt-topic','mqtt-user')) AS delivered,
              (SELECT count(*) FROM evidence WHERE mode='full' AND mqtt_state='failed') AS failed,
              (SELECT count(DISTINCT destination) FROM evidence
                WHERE mode='full' AND mqtt_state='recorded' AND NOT published
                  AND kind IN ('mqtt-topic','mqtt-user')) AS unproven
         ), errors AS (
            SELECT json_group_array(problem) AS messages FROM (
                SELECT CASE WHEN mqtt_state='failed'
                            THEN 'Failed sending to target ' || destination || ' with error: ' ||
                                 coalesce(mqtt_error,'Unknown error')
                            ELSE 'Failed sending to target ' || destination ||
                                 ' with error: The delivery publication is missing.' END AS problem
                FROM evidence
                WHERE mode='full' AND (mqtt_state='failed' OR (mqtt_state='recorded' AND NOT published))
                ORDER BY delivery_key LIMIT {DELIVERY_ERRORS_LIMIT}
            )
         ), providers AS (
            SELECT coalesce(group_concat(term,' '),'') AS terms FROM (
                SELECT DISTINCT p.name || ' ' || p.provider || ' ' || p.channel AS term
                FROM platform_messaging_delivery_recipients r
                JOIN platform_messaging_provider_catalog p
                  ON (p.project_id,p.id,p.sequence)=(r.project_id,r.provider_id,r.provider_sequence)
                WHERE (r.project_id,r.message_id,r.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
                  AND r.mode='full'
                ORDER BY term
            )
         )
         UPDATE platform_messaging_messages
         SET status=CASE WHEN summary.failed=0 AND summary.unproven=0 AND summary.delivered>0
                         THEN 'sent' ELSE 'failed' END,
             delivered_total=summary.delivered,delivered_at={STAMP},updated_at={STAMP},revision=revision+1,
             delivery_errors=CASE WHEN summary.delivered=0 AND summary.failed=0 AND summary.unproven=0
                 THEN json_array('Unknown error') ELSE errors.messages END,
             provider_terms=providers.terms
         FROM summary CROSS JOIN errors CROSS JOIN providers
         WHERE (project_id,id,sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND status='processing'
           AND EXISTS (
             SELECT 1 FROM platform_messaging_delivery_plans
             WHERE (project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND phase='ready'
           )
           AND NOT EXISTS (
             SELECT 1 FROM platform_messaging_delivery_recipients
             WHERE (project_id,message_id,message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND mode IN ('full','wake') AND mqtt_state='pending'
           )"
    ))
    .bind_refs(wake.args().iter())?
    .run()
    .await?;
    Ok(())
}

async fn append(db: &D1Database, wake: &Wake, destination: &Destination, payload: &str) -> Result<()> {
    let wire_topic = &destination.destination;
    let owner_topic = destination.kind == "mqtt-user";
    let valid = if owner_topic {
        valid_id(&destination.user_id) && wire_topic.strip_prefix("users/") == Some(destination.user_id.as_str())
    } else {
        valid_id(wire_topic)
    };
    if !valid {
        return reject_invalid(db, wake, destination).await;
    }
    let topic_id =
        if owner_topic { format!("{:x}", Md5::digest(wire_topic.as_bytes())) } else { wire_topic.to_owned() };
    let ledger_id = identifiers::unique()?;
    let fixed = wake.args();
    let route = [
        destination.delivery_key.as_str(),
        wire_topic,
        &topic_id,
        if owner_topic { "1" } else { "0" },
        destination.user_id.as_str(),
    ]
    .map(D1Type::Text);
    let topic = db
        .prepare(format!(
            "INSERT INTO platform_messaging_topics(project_id,id,name,subscribe,created_at,updated_at)
         SELECT ?1,?6,?5,'[]',{STAMP},{STAMP}
         WHERE ?7='1' AND EXISTS ({RECIPIENT})
           AND EXISTS (SELECT 1 FROM platform_users u WHERE u.project_id=?1 AND u.id=?8)
         ON CONFLICT(project_id,id) DO NOTHING"
        ))
        .bind_refs(fixed.iter().chain(&route))?;

    let ledger = db
        .prepare(format!(
            "INSERT INTO platform_messaging_push_ledger
            (project_id,id,topic_id,topic_sequence,delivery_sequence,message_id,message_sequence,payload,
             created_at,updated_at,created_at_ms)
         SELECT ?1,?9,t.id,t.sequence,t.delivery_sequence+1,?2,CAST(?3 AS INTEGER),?10,{STAMP},{STAMP},{NOW_MS}
         FROM platform_messaging_topics t
         WHERE ({TOPIC}) AND EXISTS ({RECIPIENT})
         ON CONFLICT(project_id,topic_sequence,message_id) DO NOTHING"
        ))
        .bind_refs(fixed.iter().chain(&route).chain([&D1Type::Text(&ledger_id), &D1Type::Text(payload)]))?;

    let publication = db
        .prepare(format!(
            "INSERT INTO platform_messaging_mqtt_publications
            (project_id,message_id,message_sequence,delivery_key,ledger_id,wire_topic,qos,payload,published_at_ms)
         SELECT ?1,?2,CAST(?3 AS INTEGER),?4,l.id,?5,
                CASE WHEN json_extract(p.options,'$.qos') IN (0,'0') THEN 0 ELSE 1 END,?9,{NOW_MS}
         FROM platform_messaging_topics t JOIN platform_messaging_push_ledger l
          ON (l.project_id,l.topic_id,l.topic_sequence,l.message_id)=(t.project_id,t.id,t.sequence,?2)
         CROSS JOIN ({RECIPIENT}) p
         WHERE {TOPIC}
           AND NOT EXISTS (
             SELECT 1 FROM platform_messaging_mqtt_publications existing
             WHERE (existing.project_id,existing.message_id,existing.message_sequence,existing.wire_topic)
                 =(?1,?2,CAST(?3 AS INTEGER),?5)
           )
         ON CONFLICT(project_id,message_id,message_sequence,delivery_key) DO NOTHING"
        ))
        .bind_refs(fixed.iter().chain(&route).chain([&D1Type::Text(payload)]))?;

    let result = db.prepare(format!(
        "UPDATE platform_messaging_delivery_recipients SET
            mqtt_state=CASE WHEN EXISTS (
                SELECT 1 FROM platform_messaging_mqtt_publications o
                WHERE (o.project_id,o.message_id,o.message_sequence,o.delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4)
            ) OR EXISTS (
                SELECT 1 FROM platform_messaging_mqtt_publications o
                WHERE (o.project_id,o.message_id,o.message_sequence,o.wire_topic)=(?1,?2,CAST(?3 AS INTEGER),?5)
            ) THEN 'recorded' ELSE 'failed' END,
            mqtt_error=CASE
                WHEN EXISTS (SELECT 1 FROM platform_messaging_mqtt_publications o
                             WHERE (o.project_id,o.message_id,o.message_sequence,o.delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4))
                  OR EXISTS (SELECT 1 FROM platform_messaging_mqtt_publications o
                             WHERE (o.project_id,o.message_id,o.message_sequence,o.wire_topic)=(?1,?2,CAST(?3 AS INTEGER),?5))
                THEN NULL
                WHEN NOT EXISTS ({RECIPIENT}) THEN 'The Appwrite push provider is unavailable.'
                WHEN ?7='1' AND EXISTS (SELECT 1 FROM platform_messaging_topics WHERE project_id=?1 AND id=?6 AND name<>?5)
                THEN 'Reserved topic id for ' || ?5 || ' collides with an existing topic'
                WHEN ?7='1' AND NOT EXISTS (SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?8)
                THEN 'The push recipient no longer exists.'
                ELSE 'Topic ' || ?5 || ' does not exist' END
         WHERE (project_id,message_id,message_sequence,delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4)
           AND mqtt_state='pending'
           AND EXISTS (
             SELECT 1 FROM platform_messaging_delivery_plans job
             WHERE (job.project_id,job.message_id,job.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND job.phase='ready'
           )
           AND EXISTS (
             SELECT 1 FROM platform_messaging_messages m
             WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND m.status='processing'
           )"
    )).bind_refs(fixed.iter().chain(&route))?;

    db.batch(vec![topic, ledger, publication, result]).await?;
    Ok(())
}

async fn reject_invalid(db: &D1Database, wake: &Wake, recipient: &Destination) -> Result<()> {
    db.prepare(
        "UPDATE platform_messaging_delivery_recipients SET mqtt_state='failed',mqtt_error='The MQTT topic is invalid.'
         WHERE (project_id,message_id,message_sequence,delivery_key)=(?1,?2,CAST(?3 AS INTEGER),?4)
           AND mqtt_state='pending'
           AND EXISTS (
             SELECT 1 FROM platform_messaging_delivery_plans job
             WHERE (job.project_id,job.message_id,job.message_sequence)=(?1,?2,CAST(?3 AS INTEGER))
               AND job.phase='ready'
           )
           AND EXISTS (
             SELECT 1 FROM platform_messaging_messages m
             WHERE (m.project_id,m.id,m.sequence)=(?1,?2,CAST(?3 AS INTEGER)) AND m.status='processing'
           )",
    )
    .bind_refs(wake.args().iter().chain([&D1Type::Text(&recipient.delivery_key)]))?
    .run()
    .await?;
    Ok(())
}

fn envelope(message: &str, data: &Value) -> Value {
    let mut envelope = Map::new();
    if !message.is_empty() {
        envelope.insert("messageId".into(), message.into());
    }
    let mut notification = Map::new();
    for key in [
        "title",
        "body",
        "icon",
        "color",
        "sound",
        "tag",
        "channelId",
        "badge",
        "action",
        "contentAvailable",
        "critical",
    ] {
        if let Some(value) = data.get(key).filter(|value| !value.is_null())
            && (!matches!(key, "title" | "body") || value != "")
        {
            notification.insert(key.into(), value.clone());
        }
    }
    if let Some(url) = data.pointer("/image/url").and_then(Value::as_str) {
        notification.insert("image".into(), url.into());
    }
    if !notification.is_empty() {
        envelope.insert("notification".into(), json!(notification));
    }
    if let Some(value) = data.get("data").filter(|value| !value.is_null()) {
        envelope.insert("data".into(), value.clone());
    }
    if let Some(value) = data.get("priority").filter(|value| !value.is_null()) {
        envelope.insert("priority".into(), if value == "high" { "high" } else { "normal" }.into());
    }
    Value::Object(envelope)
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(format!(
            "DELETE FROM platform_messaging_push_ledger WHERE rowid IN (
           SELECT rowid FROM platform_messaging_push_ledger WHERE created_at_ms<{NOW_MS}-{RETENTION_MS}
           ORDER BY created_at_ms LIMIT 500
         )"
        ))
        .run()
        .await?;
    Ok(())
}
