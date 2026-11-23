use std::{collections::BTreeSet, io::Write};

use serde_json::{Map, Value, json};

use super::{User, secrets, string_field, valid_id};
use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, nullable_number, timestamp},
};

const CREDENTIALS: [&str; 3] = ["providerAccessToken", "providerRefreshToken", "providerIdToken"];

pub(super) struct Snapshot {
    rows: Vec<Identity>,
    reservations: BTreeSet<String>,
}

struct Identity {
    id: String,
    provider: String,
    uid: String,
    email: String,
    sequence: Option<i64>,
    response: String,
    metadata: String,
    credentials: Option<String>,
}

impl Snapshot {
    pub(super) fn prepare(project: &str, user: &User, line: usize) -> Result<Option<Self>> {
        let Some(value) = user.fields.get("identities").filter(|value| !value.is_null()) else { return Ok(None) };
        let rows = value.as_array().ok_or_else(|| format!("user record {line}: identities must be an array"))?;
        let mut snapshot = Self { rows: Vec::new(), reservations: BTreeSet::new() };
        let mut ids = BTreeSet::new();
        for (index, row) in rows.iter().enumerate() {
            let invalid = |reason| format!("user record {line}, identity {}: {reason}", index + 1);
            let data = row.as_object().ok_or_else(|| invalid("expected an identity document"))?;
            let id = string_field(data, "$id", line)?;
            let email = string_field(data, "providerEmail", line)?;
            if id.is_empty() && data.keys().all(|key| key == "providerEmail") && !email.is_empty() {
                snapshot.reservations.insert(email.to_ascii_lowercase());
                continue;
            }
            let owner = string_field(data, "userId", line)?;
            let provider = string_field(data, "provider", line)?;
            let uid = string_field(data, "providerUid", line)?;
            if !valid_id(id)
                || !ids.insert(id.to_owned())
                || (!owner.is_empty() && owner != user.id)
                || provider.is_empty()
                || uid.is_empty()
            {
                return Err(invalid("invalid or duplicate identity, provider, or owner").into());
            }
            let sequence =
                serde_json::from_value::<Option<Sequence>>(data.get("$sequence").cloned().unwrap_or_default())
                    .map_err(|_| invalid("invalid identity sequence"))?;
            let sequence = parse_sequence(&sequence).map_err(|_| invalid("invalid identity sequence"))?;
            if sequence.is_some_and(|value| value <= 0) {
                return Err(invalid("identity sequence must be positive").into());
            }
            let created = string_field(data, "$createdAt", line)?;
            let updated = string_field(data, "$updatedAt", line)?;
            let expiry = string_field(data, "providerAccessTokenExpiry", line)?;
            let expire = string_field(data, "expire", line)?;
            for value in [created, updated, expiry, expire].into_iter().filter(|value| !value.is_empty()) {
                timestamp(value).map_err(|_| invalid("invalid identity date"))?;
            }
            let mut protected = Map::new();
            for key in CREDENTIALS {
                if let Some(raw) = data.get(key).filter(|raw| !raw.is_null()) {
                    let value =
                        secrets::decoded_text(raw).map_err(|_| invalid("could not open a provider credential"))?;
                    if !value.is_empty() {
                        protected.insert(key.to_owned(), Value::String(value));
                    }
                }
            }
            if let Some(value) = data.get("secrets").filter(|value| !value.is_null()) {
                let value = provider_secrets(value).map_err(|_| invalid("could not open provider data"))?;
                if !matches!(&value, Value::Array(items) if items.is_empty()) {
                    protected.insert("secrets".to_owned(), value);
                }
            }
            let credentials = if protected.is_empty() {
                None
            } else {
                Some(secrets::seal(project, &user.id, "identity", id, &Value::Object(protected).to_string())?)
            };
            let response = json!({
                "$id": id, "$createdAt": created, "$updatedAt": updated, "userId": user.id,
                "provider": provider, "providerUid": uid, "providerEmail": email,
                "providerAccessToken": "", "providerAccessTokenExpiry": expiry, "providerRefreshToken": "", "providerIdToken": "",
            }).to_string();
            let metadata = json!({
                "photo": string_field(data, "photo", line)?, "expire": expire, "scopes": data.get("scopes").cloned().unwrap_or(json!([])),
            }).to_string();
            snapshot.rows.push(Identity {
                id: id.to_owned(),
                provider: provider.to_owned(),
                uid: uid.to_owned(),
                email: email.to_owned(),
                sequence,
                response,
                metadata,
                credentials,
            });
        }
        Ok(Some(snapshot))
    }

    pub(super) fn write_sql(&self, mut output: impl Write, project: &str, user: &str) -> Result<()> {
        if self.reservations.is_empty() {
            writeln!(output, "DELETE FROM platform_identities WHERE project_id={project} AND user_id={user};")?;
        }
        writeln!(output, "DELETE FROM platform_legacy_identity_emails WHERE project_id={project} AND user_id={user};")?;
        for row in &self.rows {
            let (id, provider, uid, response, metadata) = (
                literal(&row.id),
                literal(&row.provider),
                literal(&row.uid),
                literal(&row.response),
                literal(&row.metadata),
            );
            let email = if row.email.is_empty() { "NULL".to_owned() } else { literal(&row.email) };
            let sequence = nullable_number(row.sequence);
            let credentials = row.credentials.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            if !self.reservations.is_empty() {
                writeln!(
                    output,
                    "DELETE FROM platform_identities WHERE project_id={project} AND user_id={user} AND id={id};"
                )?;
            }
            writeln!(output, "INSERT INTO platform_identities
                (project_id,id,user_id,provider,provider_uid,provider_email,source_sequence,response,metadata,credentials)
                VALUES ({project},{id},{user},{provider},{uid},{email},{sequence},{response},{metadata},{credentials});")?;
        }
        for email in &self.reservations {
            let email = literal(email);
            writeln!(
                output,
                "INSERT INTO platform_legacy_identity_emails(project_id,user_id,email)
                SELECT {project},{user},{email} WHERE NOT EXISTS (SELECT 1 FROM platform_identities
                    WHERE project_id={project} AND user_id={user} AND lower(provider_email)={email});"
            )?;
        }
        Ok(())
    }
}

fn provider_secrets(raw: &Value) -> Result<Value> {
    let embedded = raw.as_str().and_then(|value| serde_json::from_str::<Value>(value).ok());
    let data = embedded.as_ref().unwrap_or(raw);
    let sealed = data
        .as_object()
        .is_some_and(|data| ["version", "method", "iv", "data", "tag"].iter().all(|field| data.contains_key(*field)));
    if sealed {
        let text = secrets::decoded_text(data)?;
        return Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)));
    }
    Ok(embedded.unwrap_or_else(|| raw.clone()))
}
