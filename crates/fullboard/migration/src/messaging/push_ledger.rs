use serde::Deserialize;
use serde_json::Value;

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::literal,
};

use super::{Document, identifier, integer};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PushLedger {
    #[serde(flatten)]
    pub(super) document: Document,
    topic: String,
    topic_internal_id: Option<Sequence>,
    message_id: String,
    message_internal_id: Option<Sequence>,
    #[serde(rename = "sequence")]
    delivery_sequence: i64,
    data: Value,
}

impl PushLedger {
    pub(super) fn sql(&self, project: &str, sequence: Option<i64>, created_at_ms: i64) -> Result<String> {
        let topic_sequence = parse_sequence(&self.topic_internal_id)?;
        let message_sequence = parse_sequence(&self.message_internal_id)?;
        if !identifier(&self.topic)
            || !identifier(&self.message_id)
            || self.delivery_sequence <= 0
            || [topic_sequence, message_sequence].into_iter().flatten().any(|sequence| sequence <= 0)
        {
            return Err("invalid push ledger binding or sequence".into());
        }
        let payload = match &self.data {
            Value::String(payload) => {
                serde_json::from_str::<Value>(payload).map_err(|_| "push ledger payload is not valid JSON")?;
                payload.clone()
            }
            Value::Object(_) | Value::Array(_) => self.data.to_string(),
            _ => return Err("push ledger data must be JSON".into()),
        };
        let fields = [
            literal(project),
            literal(&self.document.id),
            integer(sequence),
            literal(&self.topic),
            integer(topic_sequence),
            self.delivery_sequence.to_string(),
            literal(&self.message_id),
            integer(message_sequence),
            literal(&payload),
            literal(&self.document.created_at),
            literal(self.document.updated_at()),
            created_at_ms.to_string(),
        ]
        .join(",");
        Ok(format!(
            "INSERT INTO platform_messaging_push_ledger
                (project_id,id,source_sequence,topic_id,topic_sequence,delivery_sequence,message_id,message_sequence,
                 payload,created_at,updated_at,created_at_ms)
             VALUES ({fields})
             ON CONFLICT(project_id,id) DO UPDATE SET
               source_sequence=excluded.source_sequence,topic_id=excluded.topic_id,topic_sequence=excluded.topic_sequence,
               delivery_sequence=excluded.delivery_sequence,message_id=excluded.message_id,
               message_sequence=excluded.message_sequence,payload=excluded.payload,
               created_at=excluded.created_at,updated_at=excluded.updated_at,created_at_ms=excluded.created_at_ms;"
        ))
    }
}
