use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use worker::{
    Result,
    d1::{D1Database, D1Type},
};

use crate::databases::valid_id;

use super::auth::Identity;

pub(super) fn reserved(topic: &str) -> Option<&str> {
    topic.strip_prefix("users/").filter(|name| !name.contains('/'))
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Subscription {
    pub(super) qos: u8,
    pub(super) generation: String,
}

#[derive(Deserialize)]
struct Topic {
    generation: String,
    qos: Option<u8>,
}

pub(super) async fn authorize(
    db: &D1Database,
    identity: &Identity,
    wire: &str,
    qos: u8,
) -> Result<Option<Subscription>> {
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
    let topic = db
        .prepare(
            "SELECT CAST(t.sequence AS TEXT) AS generation,t.qos FROM platform_messaging_topics t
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
    Ok(match topic {
        Some(topic) => Some(Subscription { qos: qos.min(topic.qos.unwrap_or(1)), generation: topic.generation }),
        None if owner.is_some() => Some(Subscription { qos: qos.min(1), generation: String::new() }),
        None => None,
    })
}
