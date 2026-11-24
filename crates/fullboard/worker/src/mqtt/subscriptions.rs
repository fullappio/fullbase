use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{databases::valid_id, origin::variable};

use super::{Socket, auth::Identity, packet};

const PAGE: usize = 16;

pub(super) fn reserved(topic: &str) -> Option<&str> {
    topic.strip_prefix("users/").filter(|name| !name.contains('/'))
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Subscription {
    pub(super) qos: u8,
    generation: String,
    stream: u64,
    cursor: u64,
    sent: u64,
    replay_after: u64,
    replay_to: u64,
    /// The lowest sequence the client refused with a PUBACK failure reason. The cursor stays
    /// below it so a later session replays the message instead of treating it as delivered.
    #[serde(default)]
    failed: Option<u64>,
    pending: VecDeque<Pending>,
}

impl Subscription {
    pub(super) fn replaying(&self) -> bool {
        self.qos > 0 && self.replay_after < self.replay_to
    }

    /// Advances the durable cursor to `sequence`, never past a refused delivery.
    fn advance(&mut self, sequence: u64) {
        let ceiling = self.failed.map_or(sequence, |failed| failed.saturating_sub(1));
        self.cursor = self.cursor.max(sequence.min(ceiling));
    }

    pub(super) async fn authorized(&self, db: &D1Database, identity: &Identity, wire: &str) -> Result<bool> {
        Ok(lookup(db, identity, wire)
            .await?
            .is_some_and(|topic| topic.generation == self.generation || reserved(wire).is_some()))
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Pending {
    id: u16,
    sequence: u64,
    ack: bool,
}

#[derive(Default, Deserialize)]
struct Topic {
    generation: String,
    qos: Option<u8>,
    tail: String,
    stream: String,
    expiry: Option<i32>,
}

async fn lookup(db: &D1Database, identity: &Identity, wire: &str) -> Result<Option<Topic>> {
    if wire.contains(['#', '+']) {
        return Ok(None);
    }
    let owner = reserved(wire);
    let id = if let Some(owner) = owner {
        if owner != identity.user {
            return Ok(None);
        }
        format!("{:x}", Md5::digest(wire.as_bytes()))
    } else {
        if !valid_id(wire) {
            return Ok(None);
        }
        wire.to_owned()
    };
    let row = db
        .prepare(
            "SELECT CAST(t.sequence AS TEXT) AS generation,t.qos,CAST(t.delivery_sequence AS TEXT) AS tail,
                CAST(coalesce((SELECT max(stream_sequence) FROM platform_messaging_mqtt_publications
                       WHERE (project_id,wire_topic)=(?1,?3)),0) AS TEXT) AS stream,
                coalesce(t.expiry,(SELECT min(CAST(json_extract(p.options,'$.expiry') AS INTEGER))
                   FROM platform_messaging_provider_catalog p
                   WHERE p.project_id=?1 AND p.provider='appwrite' AND p.channel='push' AND p.enabled=1
                     AND json_extract(p.options,'$.expiry') IS NOT NULL)) AS expiry
         FROM platform_messaging_topics t
         WHERE (t.project_id,t.id)=(?1,?2)
           AND ((?5='1' AND t.name=?3) OR (?5='0' AND (substr(t.name,1,6)<>'users/' OR instr(substr(t.name,7),'/')<>0)
             AND EXISTS (SELECT 1 FROM platform_messaging_subscribers s
                         WHERE (s.project_id,s.topic_id,s.user_id)=(?1,t.id,?4))))",
        )
        .bind_refs(
            [identity.project.as_str(), &id, wire, &identity.user, if owner.is_some() { "1" } else { "0" }]
                .map(D1Type::Text)
                .iter(),
        )?
        .first::<Topic>(None)
        .await?;
    Ok(row.or_else(|| owner.is_some().then(Topic::default)))
}

pub(super) async fn open(
    env: &Env,
    db: &D1Database,
    identity: &Identity,
    client: &str,
    wire: &str,
    qos: u8,
    previous: Option<Subscription>,
) -> Result<Option<Subscription>> {
    let Some(topic) = lookup(db, identity, wire).await? else { return Ok(None) };
    let qos = qos.min(topic.qos.unwrap_or(1));
    if let Some(mut previous) = previous.filter(|current| current.generation == topic.generation) {
        previous.qos = qos;
        return Ok(Some(previous));
    }

    #[derive(Deserialize)]
    struct Cursor {
        bound: String,
        sequence: String,
    }
    let tail = number(&topic.tail);
    let stored = db
        .prepare(
            "SELECT CAST(topic_sequence AS TEXT) AS bound, CAST(delivery_sequence AS TEXT) AS sequence
         FROM platform_mqtt_cursors WHERE (project_id,user_id,client_id,topic)=(?1,?2,?3,?4)
           AND touched_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER)-604800000",
        )
        .bind_refs([identity.project.as_str(), &identity.user, client, wire].map(D1Type::Text).iter())?
        .first::<Cursor>(None)
        .await?;
    let from = stored.map_or(tail, |stored| {
        let previous = number(&stored.sequence);
        if stored.bound == topic.generation && previous <= tail { previous } else { 0 }
    });
    let floor = if qos == 0 || topic.expiry == Some(0) { tail } else { from.max(tail.saturating_sub(depth(env))) };
    let result = Subscription {
        qos,
        generation: topic.generation,
        stream: number(&topic.stream),
        cursor: floor,
        sent: floor,
        replay_after: floor,
        replay_to: tail,
        failed: None,
        pending: VecDeque::new(),
    };
    persist(db, identity, client, wire, &result).await?;
    Ok(Some(result))
}

fn depth(env: &Env) -> u64 {
    variable(env, "_APP_MQTT_REPLAY_DEPTH").and_then(|value| value.parse::<u32>().ok()).unwrap_or(5).max(1).into()
}

fn number(text: &str) -> u64 {
    text.parse().unwrap_or_default()
}

async fn persist(db: &D1Database, identity: &Identity, client: &str, wire: &str, sub: &Subscription) -> Result<()> {
    if sub.generation.is_empty() {
        return Ok(());
    }
    let cursor = sub.cursor.to_string();
    db.prepare(
        "INSERT INTO platform_mqtt_cursors(project_id,user_id,client_id,topic,topic_sequence,delivery_sequence,touched_at_ms)
         SELECT ?1,?2,?3,?4,CAST(?5 AS INTEGER),CAST(?6 AS INTEGER),CAST(unixepoch('subsec')*1000 AS INTEGER)
         WHERE EXISTS (SELECT 1 FROM platform_messaging_topics t WHERE (t.project_id,t.sequence)=(?1,CAST(?5 AS INTEGER)))
         ON CONFLICT(project_id,user_id,client_id,topic) DO UPDATE SET
           delivery_sequence=CASE WHEN topic_sequence=excluded.topic_sequence
                 AND delivery_sequence<=(SELECT delivery_sequence FROM platform_messaging_topics
                     WHERE (project_id,sequence)=(?1,CAST(?5 AS INTEGER)))
               THEN max(delivery_sequence,excluded.delivery_sequence) ELSE excluded.delivery_sequence END,
           topic_sequence=excluded.topic_sequence,touched_at_ms=excluded.touched_at_ms"
    ).bind_refs([identity.project.as_str(),&identity.user,client,wire,&sub.generation,&cursor].map(D1Type::Text).iter())?.run().await?;
    Ok(())
}

#[derive(Deserialize)]
struct Publication {
    sequence: String,
    stream: Option<String>,
    qos: u8,
    payload: String,
}

async fn backlog(
    db: &D1Database,
    identity: &Identity,
    sub: &Subscription,
    expiry: Option<i32>,
    limit: u32,
) -> Result<Vec<Publication>> {
    if expiry == Some(0) {
        return Ok(Vec::new());
    }
    let after = sub.replay_after.to_string();
    let to = sub.replay_to.to_string();
    db.prepare(
        "WITH pending AS (
            SELECT delivery_sequence,payload,created_at_ms FROM platform_messaging_push_ledger
            WHERE (project_id,topic_sequence)=(?1,CAST(?2 AS INTEGER))
              AND delivery_sequence>CAST(?3 AS INTEGER) AND delivery_sequence<=CAST(?4 AS INTEGER)
         )
         SELECT CAST(delivery_sequence AS TEXT) AS sequence,NULL AS stream,1 AS qos,payload
         FROM pending WHERE delivery_sequence>coalesce(
              (SELECT max(delivery_sequence) FROM pending
               WHERE ?5 IS NOT NULL AND created_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)-?5*1000),0)
         ORDER BY delivery_sequence LIMIT ?6",
    )
    .bind_refs(
        [
            D1Type::Text(&identity.project),
            D1Type::Text(&sub.generation),
            D1Type::Text(&after),
            D1Type::Text(&to),
            expiry.map_or(D1Type::Null, D1Type::Integer),
            D1Type::Integer(limit as i32),
        ]
        .iter(),
    )?
    .all()
    .await?
    .results()
}

async fn live(
    db: &D1Database,
    identity: &Identity,
    wire: &str,
    sub: &Subscription,
    limit: u32,
) -> Result<Vec<Publication>> {
    db.prepare(
        "SELECT CAST(l.delivery_sequence AS TEXT) AS sequence,CAST(o.stream_sequence AS TEXT) AS stream,o.qos,o.payload
         FROM platform_messaging_mqtt_publications o JOIN platform_messaging_push_ledger l
           ON (l.project_id,l.id)=(o.project_id,o.ledger_id)
         WHERE (o.project_id,o.wire_topic)=(?1,?2) AND l.topic_sequence=CAST(?3 AS INTEGER)
           AND o.stream_sequence>CAST(?4 AS INTEGER)
         ORDER BY o.stream_sequence LIMIT ?5",
    )
    .bind_refs(
        [
            D1Type::Text(&identity.project),
            D1Type::Text(wire),
            D1Type::Text(&sub.generation),
            D1Type::Text(&sub.stream.to_string()),
            D1Type::Integer(limit as i32),
        ]
        .iter(),
    )?
    .all()
    .await?
    .results()
}

pub(super) async fn flush(
    db: &D1Database,
    send: &mut impl AsyncFnMut(&[u8]) -> Result<()>,
    socket: &mut Socket,
    replay_filters: Option<&[&str]>,
) -> Result<Option<u8>> {
    let Some(identity) = socket.identity.clone() else {
        return Ok(None);
    };
    if socket.filters.is_empty() {
        return Ok(None);
    }
    if !identity.active(db).await? {
        return Ok(Some(0x87));
    }
    let mut slots = usize::from(socket.receive_maximum)
        .min(64)
        .saturating_sub(socket.filters.values().map(|sub| sub.pending.len()).sum::<usize>());
    let budget = if replay_filters.is_some() { slots } else { PAGE };
    let mut sent = 0;
    let mut used: Vec<u16> = socket.filters.values().flat_map(|sub| sub.pending.iter().map(|item| item.id)).collect();
    let mut revoked = Vec::new();
    let (names, first) = if let Some(filters) = replay_filters {
        (filters.iter().map(|wire| (*wire).to_owned()).collect::<Vec<_>>(), 0)
    } else {
        let names: Vec<_> = socket.filters.keys().cloned().collect();
        let first = names.partition_point(|wire| wire <= &socket.scan_after);
        (names, first)
    };
    for wire in names[first..].iter().chain(&names[..first]) {
        if sent >= budget {
            break;
        }
        if replay_filters.is_none() {
            socket.scan_after.clone_from(wire);
        }
        let sub = socket.filters.get_mut(wire).expect("known subscribed topic");
        let Some(topic) = lookup(db, &identity, wire).await? else {
            revoked.push(wire.clone());
            continue;
        };
        if sub.generation != topic.generation {
            if reserved(wire).is_none() {
                revoked.push(wire.clone());
                continue;
            }
            // The implicit user topic can be provisioned after SUBSCRIBE.
            sub.generation = topic.generation;
            sub.pending.clear();
            sub.failed = None;
            sub.cursor = 0;
            sub.sent = 0;
            sub.replay_after = 0;
            sub.replay_to = 0;
        }
        if sub.generation.is_empty() || (sub.qos > 0 && slots == 0) {
            continue;
        }
        let start = sub.cursor;
        let replaying = sub.replaying();
        if replay_filters.is_some() && !replaying {
            continue;
        }
        let remaining = budget - sent;
        let limit = if sub.qos > 0 { remaining.min(slots) } else { remaining };
        let rows = if replaying {
            backlog(db, &identity, sub, topic.expiry, limit as u32).await?
        } else {
            live(db, &identity, wire, sub, limit as u32).await?
        };

        let Some(current) = lookup(db, &identity, wire).await? else {
            revoked.push(wire.clone());
            continue;
        };
        if current.generation != sub.generation {
            continue;
        }
        if !rows.is_empty() && !identity.active(db).await? {
            return Ok(Some(0x87));
        }
        if replaying && sub.pending.is_empty() {
            let floor = rows.first().map_or(sub.replay_to, |row| number(&row.sequence).saturating_sub(1));
            sub.advance(floor);
            sub.sent = sub.sent.max(floor);
        }
        let count = rows.len();
        for row in rows {
            let sequence = number(&row.sequence);
            let qos = row.qos.min(sub.qos).min(current.qos.unwrap_or(1));
            let id = (qos > 0).then(|| {
                loop {
                    socket.next_packet = socket.next_packet.wrapping_add(1).max(1);
                    if !used.contains(&socket.next_packet) {
                        break socket.next_packet;
                    }
                }
            });
            let frame = packet::publish(wire, &row.payload, id, replaying, socket.version);
            if frame.len() > socket.maximum_packet as usize {
                return Ok(Some(0x95));
            }
            send(&frame).await?;
            sent += 1;
            if let Some(id) = id {
                sub.pending.push_back(Pending { id, sequence, ack: false });
                slots -= 1;
                used.push(id);
            }
            sub.sent = sub.sent.max(sequence);
            if let Some(stream) = row.stream {
                sub.stream = number(&stream);
            } else {
                sub.replay_after = sequence;
            }
        }
        if replaying && count < limit {
            sub.replay_after = sub.replay_to;
            sub.sent = sub.sent.max(sub.replay_to);
        }
        if !replaying && sub.qos == 0 {
            sub.replay_after = sub.replay_to;
        }
        if sub.pending.is_empty() {
            sub.advance(sub.sent);
        }
        if sub.cursor > start || count > 0 {
            persist(db, &identity, &socket.client, wire, sub).await?;
        }
    }
    for wire in revoked {
        socket.filters.remove(&wire);
    }
    Ok(None)
}

/// Applies a client PUBACK. A success reason moves the durable cursor; a failure reason keeps
/// the delivery unacknowledged so a later session replays it instead of dropping it. The
/// reference ignores the reason entirely, so this is a deliberate reliability improvement: a
/// negative acknowledgement must not be recorded as a delivery.
pub(super) async fn ack(db: &D1Database, socket: &mut Socket, id: u16, reason: u8) -> Result<()> {
    let accepted = matches!(reason, 0 | 0x10);
    let Some(identity) = &socket.identity else { return Ok(()) };
    for (wire, sub) in &mut socket.filters {
        let Some(index) = sub.pending.iter().position(|pending| pending.id == id) else { continue };
        let cursor = sub.cursor;
        if accepted {
            sub.pending[index].ack = true;
            while sub.pending.front().is_some_and(|pending| pending.ack) {
                let pending = sub.pending.pop_front().expect("checked cursor queue head");
                sub.advance(pending.sequence);
            }
            if sub.pending.is_empty() {
                sub.advance(sub.sent);
            }
        } else {
            let refused = sub.pending.remove(index).expect("checked pending index").sequence;
            sub.failed = Some(sub.failed.map_or(refused, |current| current.min(refused)));
        }
        if sub.cursor > cursor {
            persist(db, identity, &socket.client, wire, sub).await?;
        }
        break;
    }
    Ok(())
}
