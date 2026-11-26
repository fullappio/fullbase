use chrono::{SecondsFormat, TimeDelta};
use serde_json::{Map, Number, Value, json};
use worker::{Date, Request, Response, Result, js_sys::Date as JsDate};

use super::{Change, Schema, Target, schema};
use crate::{
    access::Denial,
    collections::{collection_missing, invalid_id},
    databases::{Family, valid_id},
    http,
    permissions::format as permission,
    records::numbers::{self, Direction, Domain, Failure},
    transactions::{self, SnapshotAccess, StagedAction, StagedView, StagedWrite},
};

impl Target<'_> {
    pub(in crate::records) async fn change_number(
        &self,
        request: &mut Request,
        id: &str,
        field: &str,
        direction: Direction,
    ) -> Result<Response> {
        let text = request.text().await?;
        let body = if text.trim().is_empty() {
            Map::new()
        } else {
            match serde_json::from_str::<Map<String, Value>>(&text) {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            }
        };
        let url = request.url()?;
        let parameter = |name: &str| {
            body.get(name).cloned().or_else(|| {
                url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| Value::String(value.into_owned()))
            })
        };
        let amount = match parameter("value") {
            Some(value) => match number(&value) {
                Some(number) => number,
                None => return invalid_number("value"),
            },
            None => Number::from(1),
        };
        let bound = match parameter(direction.bound_name()).filter(|value| !value.is_null()) {
            Some(value) => match number(&value) {
                Some(number) => Some(number),
                None => return invalid_number(direction.bound_name()),
            },
            None => None,
        };
        let transaction = parameter("transactionId").filter(|value| !value.is_null());
        let transaction = match transaction.as_ref() {
            Some(Value::String(id)) if valid_id(id) => Some(id.as_str()),
            Some(_) => return invalid_id("transactionId"),
            None => None,
        };
        let Some(schema) = self.schema().await? else { return collection_missing(self.tables(), self.args[2]) };
        let change = numbers::Change { field, direction, amount: &amount, bound: bound.as_ref() };
        if let Some(transaction) = transaction {
            return self.stage_number(id, transaction, &change, &schema).await;
        }
        if !change.positive() {
            return Failure::NonPositive.response(self.family, None);
        }
        let read_grants =
            serde_json::to_string(&self.roles.iter().map(|role| permission("read", role)).collect::<Vec<_>>())?;
        for _ in 0..4 {
            let Some(previous) = self.snapshot(id, &read_grants).await? else {
                return Failure::MissingRecord(id.to_owned()).response(self.family, None);
            };
            if previous.granted == 0 && previous.read_granted == 0 {
                return Failure::MissingRecord(id.to_owned()).response(self.family, None);
            }
            let domain = match self.number_domain(field, &schema) {
                Ok(domain) => domain,
                Err(error) if previous.read_granted != 0 => return error.response(self.family, None),
                Err(_) => return Failure::MissingRecord(id.to_owned()).response(self.family, None),
            };
            if previous.granted == 0 {
                return Denial::Unauthorized.response();
            }
            let mut data: Map<String, Value> = serde_json::from_str(&previous.response)?;
            let updated = match change.apply(domain, data.get(field)) {
                Ok(updated) => updated,
                Err(error) => return error.response(self.family, None),
            };
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let changed = updated.is_some();
            if let Some(updated) = updated {
                data.insert(field.to_owned(), updated);
                let next = data
                    .get("$updatedAt")
                    .and_then(Value::as_str)
                    .and_then(schema::parse_timestamp)
                    .and_then(|old| old.checked_add_signed(TimeDelta::milliseconds(1)))
                    .filter(|next| schema::parse_timestamp(&now).is_some_and(|now| *next > now))
                    .map_or_else(|| now.clone(), |next| next.to_rfc3339_opts(SecondsFormat::Millis, true));
                data.insert("$updatedAt".to_owned(), Value::from(next));
            }
            let write = Change {
                previous: Some(&previous),
                allowed_actions: self.args[3],
                check_unique: changed,
                write_record: changed,
            };
            if let Some(response) = self.store(id, "update", data, write, &now, &schema, &[]).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    pub(super) async fn stage_number(
        &self,
        id: &str,
        transaction: &str,
        change: &numbers::Change<'_>,
        schema: &Schema,
    ) -> Result<Response> {
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        let domain = self.number_domain(change.field, schema);
        let replay = change.replay(&domain);
        let previous = transactions::snapshot(
            self.db,
            args,
            self.family,
            transaction,
            id,
            self.roles,
            SnapshotAccess::ReadOrUpdate,
        )
        .await?;
        let mut data: Map<String, Value> =
            previous.as_ref().map(|snapshot| serde_json::from_str(&snapshot.response)).transpose()?.unwrap_or_default();
        let mut preview: Map<String, Value> = previous
            .as_ref()
            .and_then(|snapshot| snapshot.preview_patch.as_deref())
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let view_patch: Option<Map<String, Value>> = previous
            .as_ref()
            .and_then(|snapshot| snapshot.view_patch.as_deref())
            .map(serde_json::from_str)
            .transpose()?;
        let wire: Option<Map<String, Value>> = previous
            .as_ref()
            .filter(|_| view_patch.is_some())
            .and_then(|snapshot| snapshot.wire.as_deref())
            .map(serde_json::from_str)
            .transpose()?;
        let updated = if previous.is_some() {
            let raw = if let Some(wire) = &wire {
                wire.get(change.field)
            } else {
                preview.get(change.field).or_else(|| data.get(change.field))
            };
            if let Some(value) = change.preview(raw) {
                preview.insert(change.field.to_owned(), Value::Number(value));
            }
            if change.positive() {
                domain.and_then(|domain| change.apply(domain, data.get(change.field)))
            } else {
                Err(Failure::NonPositive)
            }
        } else {
            Err(Failure::MissingRecord(id.to_owned()))
        };
        let (error, unchanged) = match updated {
            Ok(Some(value)) => {
                data.insert(change.field.to_owned(), value);
                (None, false)
            }
            Ok(None) => (None, true),
            Err(error) => (Some(error), false),
        };
        if let Some(rejected) = transactions::stage_write(
            self.db,
            StagedWrite {
                args,
                family: self.family,
                transaction,
                record: id,
                revision: &schema.revision,
                data: &data,
                validation_error: None,
                action: "update",
                previous: previous.as_ref(),
                preview_patch: Some(&preview),
                patch: None,
                view_patch: view_patch
                    .as_ref()
                    .zip(previous.as_ref())
                    .map(|(patch, previous)| StagedView { patch, merge_committed: previous.merge_committed != 0 }),
                relations: &[],
                nested: &[],
                special: StagedAction::Numeric { error: error.as_ref(), unchanged, spec: &replay },
            },
        )
        .await?
        {
            return Ok(rejected);
        }
        // The reference answers with its mock document: no `$permissions`, and the model filter
        // fills the three stored attributes it lacks with "".
        let parent = if self.tables() { "$tableId" } else { "$collectionId" };
        http::json_response(&json!({
            "$id": id,
            "$databaseId": self.args[1],
            (parent): self.args[2],
            "$sequence": "",
            "$createdAt": "",
            "$updatedAt": "",
            (change.field): change.amount,
        }))
    }

    fn number_domain(&self, field: &str, schema: &Schema) -> std::result::Result<Domain, Failure> {
        if self.family == Family::Documents {
            return Ok(Domain::Dynamic);
        }
        let definition = schema
            .attributes
            .iter()
            .find(|attribute| attribute.key == field)
            .ok_or_else(|| Failure::MissingField(field.to_owned()))?;
        definition.number_domain().ok_or_else(|| Failure::NonNumeric(field.to_owned()))
    }
}

pub(super) fn number(value: &Value) -> Option<Number> {
    match value {
        Value::Number(number) => Some(number.clone()),
        Value::String(value) => value.trim().parse().ok(),
        _ => None,
    }
}

fn invalid_number(parameter: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid '{parameter}' param: Value must be a valid number"))
}
