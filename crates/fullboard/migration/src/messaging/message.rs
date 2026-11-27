use serde::Deserialize;
use serde_json::{Value, json};

use crate::Result;
use crate::projects::{literal, timestamp};

use super::{Document, identifier, integer};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Message {
    #[serde(flatten)]
    pub(super) document: Document,
    provider_type: String,
    #[serde(default = "draft", alias = "messageStatus")]
    status: String,
    data: Value,
    topics: Option<Vec<String>>,
    users: Option<Vec<String>>,
    targets: Option<Vec<String>>,
    scheduled_at: Option<String>,
    schedule_id: Option<String>,
    schedule_internal_id: Option<String>,
    delivered_at: Option<String>,
    #[serde(default)]
    delivered_total: i64,
    delivery_errors: Option<Vec<String>>,
    description: Option<String>,
}

fn draft() -> String {
    "draft".into()
}

impl Message {
    pub(super) fn sql(&self, project: &str, sequence: Option<i64>) -> Result<String> {
        if !matches!(self.provider_type.as_str(), "email" | "sms" | "push") {
            return Err("invalid message provider type".into());
        }
        if !matches!(self.status.as_str(), "draft" | "scheduled" | "processing" | "sent" | "failed") {
            return Err("invalid message status".into());
        }
        if self.delivered_total < 0 {
            return Err("message delivered total must be non-negative".into());
        }
        let data: Value = if let Some(data) = self.data.as_str() {
            serde_json::from_str(data).map_err(|_| "invalid encoded message data")?
        } else {
            self.data.clone()
        };
        if !data.is_object() && !data.is_array() {
            return Err("message data must contain an object or array".into());
        }
        let mut recipients = Vec::new();
        for (field, values) in [("topics", &self.topics), ("users", &self.users), ("targets", &self.targets)] {
            let values = values.as_deref().unwrap_or_default();
            if values.iter().any(|id| !identifier(id)) {
                return Err(format!("invalid message {field} ID").into());
            }
            if values.iter().collect::<std::collections::BTreeSet<_>>().len() != values.len() {
                return Err(format!("duplicate message {field} ID").into());
            }
            recipients.push(serde_json::to_string(values)?);
        }
        let scheduled_at = self.scheduled_at.as_deref().filter(|date| !date.is_empty());
        let scheduled_at_ms = scheduled_at.map(timestamp).transpose().map_err(|_| "invalid scheduled date")?;
        if self.status == "scheduled" && scheduled_at.is_none() {
            return Err("scheduled messages require a scheduled date".into());
        }
        let delivered_at = self.delivered_at.as_deref().filter(|date| !date.is_empty());
        delivered_at.map(timestamp).transpose().map_err(|_| "invalid delivery date")?;
        let errors = self.delivery_errors.as_ref().map(|errors| json!(errors).to_string());
        // The reference dispatches a scheduled message from its `schedules`
        // document (Tasks/ScheduleMessages.php): a message without a
        // `scheduleInternalId` has none in the export and is never sent.
        let schedule_internal_id = self.schedule_internal_id.as_deref().filter(|id| !id.is_empty());
        let dispatch_due =
            (self.status == "scheduled" && schedule_internal_id.is_some()).then_some(scheduled_at_ms).flatten();
        let nullable = |text: Option<&str>| text.map_or_else(|| "NULL".to_owned(), literal);
        let fields = [
            literal(project),
            literal(&self.document.id),
            integer(sequence),
            literal(&self.document.created_at),
            literal(self.document.updated_at()),
            literal(&self.provider_type),
            literal(&self.status),
            literal(&data.to_string()),
            literal(&recipients[0]),
            literal(&recipients[1]),
            literal(&recipients[2]),
            nullable(scheduled_at),
            integer(scheduled_at_ms),
            integer(dispatch_due),
            nullable(self.schedule_id.as_deref()),
            nullable(self.schedule_internal_id.as_deref()),
            nullable(delivered_at),
            self.delivered_total.to_string(),
            nullable(errors.as_deref()),
            nullable(self.description.as_deref()),
        ]
        .join(",");
        Ok(format!(
            "INSERT INTO platform_messaging_messages
             (project_id,id,sequence,created_at,updated_at,provider_type,status,data,topics,users,targets,
              scheduled_at,scheduled_at_ms,dispatch_due_at_ms,schedule_id,schedule_internal_id,delivered_at,delivered_total,delivery_errors,description)
             VALUES ({fields})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,sequence),
               created_at=excluded.created_at,updated_at=excluded.updated_at,provider_type=excluded.provider_type,
               status=excluded.status,data=excluded.data,topics=excluded.topics,users=excluded.users,targets=excluded.targets,
               scheduled_at=excluded.scheduled_at,scheduled_at_ms=excluded.scheduled_at_ms,
               dispatch_due_at_ms=excluded.dispatch_due_at_ms,schedule_id=excluded.schedule_id,
               schedule_internal_id=excluded.schedule_internal_id,delivered_at=excluded.delivered_at,
               delivered_total=excluded.delivered_total,delivery_errors=excluded.delivery_errors,
               description=excluded.description,revision=revision+1;"
        ))
    }
}
