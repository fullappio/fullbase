use serde::Deserialize;
use serde_json::json;

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
};

use super::{identifier, integer};

const PHASES: &[&str] = &["topics", "users", "targets", "emails", "targetless", "classify", "wakes", "ready", "failed"];
const KINDS: &[&str] = &["target", "email", "mqtt-topic", "mqtt-user"];
const MODES: &[&str] = &["full", "wake", "suppressed"];
const MQTT_STATES: &[&str] = &["pending", "recorded", "failed"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeliveryPlan {
    pub(super) message_id: String,
    message_sequence: Sequence,
    #[serde(default)]
    default_provider_id: Option<String>,
    #[serde(default)]
    default_provider_sequence: Option<Sequence>,
    #[serde(default)]
    default_provider: Option<String>,
    #[serde(default)]
    appwrite_provider_id: Option<String>,
    #[serde(default)]
    appwrite_provider_sequence: Option<Sequence>,
    #[serde(default = "phase")]
    phase: String,
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    revision: i64,
    #[serde(default)]
    touched_at_ms: Option<i64>,
    #[serde(default)]
    touched_at: Option<String>,
    #[serde(default)]
    recipients: Option<Vec<DeliveryRecipient>>,
    #[serde(default)]
    mqtt_users: Option<Vec<DeliveryMqttUser>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryRecipient {
    kind: String,
    #[serde(default)]
    source: String,
    destination: String,
    provider_id: String,
    provider_sequence: Sequence,
    provider: String,
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    topic_id: String,
    #[serde(default = "mode")]
    mode: String,
    #[serde(default)]
    delivery_key: Option<String>,
    #[serde(default = "mqtt_state")]
    mqtt_state: String,
    #[serde(default)]
    mqtt_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryMqttUser {
    user_id: String,
    #[serde(default)]
    topic_id: String,
}

fn phase() -> String {
    "topics".into()
}

fn mode() -> String {
    "full".into()
}

fn mqtt_state() -> String {
    "pending".into()
}

impl DeliveryPlan {
    pub(super) fn sequence(&self) -> Result<i64> {
        required_sequence(&self.message_sequence, "delivery plan message sequence")
    }

    pub(super) fn touched(&self) -> Result<i64> {
        let from_text = match self.touched_at.as_deref().filter(|value| !value.is_empty()) {
            Some(value) => Some(timestamp(value).map_err(|_| "invalid delivery plan touched date")?),
            None => None,
        };
        let touched = match (self.touched_at_ms, from_text) {
            (Some(ms), Some(text)) if ms != text => {
                return Err("delivery plan touchedAt and touchedAtMs disagree".into());
            }
            (Some(ms), _) => ms,
            (None, Some(text)) => text,
            (None, None) => return Err("delivery plan touchedAtMs or touchedAt is required".into()),
        };
        if touched < 0 {
            return Err("delivery plan touched date must not be negative".into());
        }
        Ok(touched)
    }

    pub(super) fn sql(&self, project: &str) -> Result<Vec<String>> {
        let sequence = self.sequence()?;
        if !identifier(&self.message_id) {
            return Err("invalid delivery plan message ID".into());
        }
        if !PHASES.contains(&self.phase.as_str()) {
            return Err("invalid delivery plan phase".into());
        }
        if self.revision < 0 {
            return Err("delivery plan revision must not be negative".into());
        }
        for (label, value) in [
            ("default provider ID", self.default_provider_id.as_deref()),
            ("Appwrite provider ID", self.appwrite_provider_id.as_deref()),
        ] {
            if value.is_some_and(|value| !identifier(value)) {
                return Err(format!("invalid delivery plan {label}").into());
            }
        }
        for (label, value) in [
            ("default provider sequence", &self.default_provider_sequence),
            ("Appwrite provider sequence", &self.appwrite_provider_sequence),
        ] {
            optional_sequence(value, label)?;
        }
        for (label, value) in
            [("default provider", self.default_provider.as_deref()), ("cursor", Some(self.cursor.as_str()))]
        {
            if value.is_some_and(|value| value.contains('\0')) {
                return Err(format!("invalid delivery plan {label}").into());
            }
        }
        let touched = self.touched()?;
        let default_provider_id = nullable(self.default_provider_id.as_deref());
        let default_provider_sequence =
            integer(optional_sequence(&self.default_provider_sequence, "default provider sequence")?);
        let default_provider = nullable(self.default_provider.as_deref());
        let appwrite_provider_id = nullable(self.appwrite_provider_id.as_deref());
        let appwrite_provider_sequence =
            integer(optional_sequence(&self.appwrite_provider_sequence, "Appwrite provider sequence")?);
        let mut statements = vec![format!(
            "INSERT INTO platform_messaging_delivery_plans
              (project_id,message_id,message_sequence,default_provider_id,default_provider_sequence,default_provider,
               appwrite_provider_id,appwrite_provider_sequence,phase,cursor,revision,touched_at_ms)
             VALUES ({project},{message},{sequence},{default_provider_id},{default_provider_sequence},{default_provider},
               {appwrite_provider_id},{appwrite_provider_sequence},{phase},{cursor},{revision},{touched})
             ON CONFLICT(project_id,message_id,message_sequence) DO UPDATE SET
               default_provider_id=excluded.default_provider_id,
               default_provider_sequence=excluded.default_provider_sequence,
               default_provider=excluded.default_provider,
               appwrite_provider_id=excluded.appwrite_provider_id,
               appwrite_provider_sequence=excluded.appwrite_provider_sequence,
               phase=excluded.phase,cursor=excluded.cursor,revision=excluded.revision,
               touched_at_ms=excluded.touched_at_ms;",
            project = literal(project),
            message = literal(&self.message_id),
            phase = literal(&self.phase),
            cursor = literal(&self.cursor),
            revision = self.revision,
        )];

        if let Some(recipients) = &self.recipients {
            let instance = format!(
                "(project_id,message_id,message_sequence)=({},{},{sequence})",
                literal(project),
                literal(&self.message_id)
            );
            statements.push(format!("DELETE FROM platform_messaging_delivery_recipients WHERE {instance};"));
            let mut keys = std::collections::BTreeSet::new();
            for recipient in recipients {
                let statement = recipient.sql(project, &self.message_id, sequence, &self.phase)?;
                if !keys.insert(recipient.key(&self.phase)?) {
                    return Err("duplicate delivery recipient key in one plan".into());
                }
                statements.push(statement);
            }
        }

        if let Some(users) = &self.mqtt_users {
            let instance = format!(
                "(project_id,message_id,message_sequence)=({},{},{sequence})",
                literal(project),
                literal(&self.message_id)
            );
            statements.push(format!("DELETE FROM platform_messaging_delivery_mqtt_users WHERE {instance};"));
            let mut seen = std::collections::BTreeSet::new();
            for user in users {
                if !identifier(&user.user_id)
                    || (!user.topic_id.is_empty() && !identifier(&user.topic_id))
                    || !seen.insert((user.user_id.clone(), user.topic_id.clone()))
                {
                    return Err("invalid or duplicate delivery MQTT user".into());
                }
                statements.push(format!(
                    "INSERT INTO platform_messaging_delivery_mqtt_users
                      (project_id,message_id,message_sequence,user_id,topic_id)
                     VALUES ({},{},{sequence},{},{})
                     ON CONFLICT(project_id,message_id,message_sequence,user_id,topic_id) DO NOTHING;",
                    literal(project),
                    literal(&self.message_id),
                    literal(&user.user_id),
                    literal(&user.topic_id)
                ));
            }
        }
        Ok(statements)
    }
}

impl DeliveryRecipient {
    fn key(&self, phase: &str) -> Result<String> {
        self.validate(phase)?;
        match self.delivery_key.as_deref() {
            Some(key) if !key.is_empty() => Ok(key.to_owned()),
            _ if self.kind.starts_with("mqtt-") => {
                Ok(json!([self.kind.as_str(), self.destination.as_str()]).to_string())
            }
            _ => {
                let source = if self.topic_id.is_empty() { phase } else { self.topic_id.as_str() };
                Ok(json!([self.kind.as_str(), source, self.provider_id.as_str(), self.destination.as_str()])
                    .to_string())
            }
        }
    }

    fn validate(&self, phase: &str) -> Result<()> {
        if !KINDS.contains(&self.kind.as_str()) {
            return Err("invalid delivery recipient kind".into());
        }
        if !MODES.contains(&self.mode.as_str()) {
            return Err("invalid delivery recipient mode".into());
        }
        if !MQTT_STATES.contains(&self.mqtt_state.as_str()) {
            return Err("invalid delivery recipient MQTT state".into());
        }
        if self.destination.is_empty()
            || self.destination.contains('\0')
            || self.provider.is_empty()
            || self.provider.contains('\0')
            || !identifier(&self.provider_id)
            || (!self.source.is_empty() && !identifier(&self.source))
            || (!self.topic_id.is_empty() && !identifier(&self.topic_id))
            || (self.kind != "email" && !identifier(&self.user_id))
            || (self.kind == "email" && !self.user_id.is_empty() && !identifier(&self.user_id))
            || self.delivery_key.as_deref().is_some_and(|key| key.is_empty() || key.contains('\0'))
        {
            return Err("invalid delivery recipient".into());
        }
        if !PHASES.contains(&phase) {
            return Err("invalid delivery plan phase".into());
        }
        required_sequence(&self.provider_sequence, "delivery recipient provider sequence")?;
        Ok(())
    }

    fn sql(&self, project: &str, message_id: &str, message_sequence: i64, phase: &str) -> Result<String> {
        self.validate(phase)?;
        let key = self.key(phase)?;
        let source = if self.source.is_empty() { phase } else { self.source.as_str() };
        let provider_sequence = required_sequence(&self.provider_sequence, "delivery recipient provider sequence")?;
        Ok(format!(
            "INSERT INTO platform_messaging_delivery_recipients
              (project_id,message_id,message_sequence,kind,source,destination,provider_id,provider_sequence,
               provider,user_id,topic_id,mode,delivery_key,mqtt_state,mqtt_error)
             VALUES ({project},{message},{message_sequence},{kind},{source},{destination},{provider_id},{provider_sequence},
               {provider},{user_id},{topic_id},{mode},{key},{mqtt_state},{mqtt_error})
             ON CONFLICT(project_id,message_id,message_sequence,delivery_key) DO UPDATE SET
               kind=excluded.kind,source=excluded.source,destination=excluded.destination,
               provider_id=excluded.provider_id,provider_sequence=excluded.provider_sequence,
               provider=excluded.provider,user_id=excluded.user_id,topic_id=excluded.topic_id,
               mode=excluded.mode,mqtt_state=excluded.mqtt_state,mqtt_error=excluded.mqtt_error;",
            project = literal(project),
            message = literal(message_id),
            kind = literal(&self.kind),
            source = literal(source),
            destination = literal(&self.destination),
            provider_id = literal(&self.provider_id),
            provider = literal(&self.provider),
            user_id = literal(&self.user_id),
            topic_id = literal(&self.topic_id),
            mode = literal(&self.mode),
            key = literal(&key),
            mqtt_state = literal(&self.mqtt_state),
            mqtt_error = nullable(self.mqtt_error.as_deref()),
        ))
    }
}

fn required_sequence(sequence: &Sequence, label: &str) -> Result<i64> {
    let value = match sequence {
        Sequence::Integer(value) => *value,
        Sequence::Text(value) => value.parse::<i64>().map_err(|_| format!("invalid {label}"))?,
    };
    if value <= 0 {
        return Err(format!("{label} must be positive").into());
    }
    Ok(value)
}

fn optional_sequence(sequence: &Option<Sequence>, label: &str) -> Result<Option<i64>> {
    let value = parse_sequence(sequence).map_err(|_| format!("invalid {label}"))?;
    if value.is_some_and(|value| value <= 0) {
        return Err(format!("{label} must be positive").into());
    }
    Ok(value)
}

fn nullable(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".into(), literal)
}
