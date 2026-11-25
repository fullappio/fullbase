use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, authorize_named, private_json};
use crate::{
    access::Scope,
    account::{input_named_fields, invalid_parameter, iso},
    database_queries::pagination,
    http,
};

pub(super) const READ: &[&str] = &["mocks.read"];
pub(super) const WRITE: &[&str] = &["mocks.write"];
const LIMIT: usize = 5_000;

#[derive(Clone, Copy)]
pub enum Route<'a> {
    List,
    Create,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, action: &'a str) -> Option<Self> {
        match (method, action) {
            (Method::Get, "mock-phones") => Some(Self::List),
            (Method::Post, "mock-phones") => Some(Self::Create),
            (_, action) => {
                let number = action.strip_prefix("mock-phones/").filter(|number| !number.is_empty())?;
                match method {
                    Method::Get => Some(Self::Get(number)),
                    Method::Put => Some(Self::Update(number)),
                    Method::Delete => Some(Self::Delete(number)),
                    _ => None,
                }
            }
        }
    }

    pub(super) fn scope(self) -> Scope {
        match self {
            Self::List | Self::Get(_) => Scope::ProjectRead,
            _ => Scope::ProjectWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        target: &str,
    ) -> Result<Response> {
        let names: &'static [&'static str] = if matches!(self, Self::List | Self::Get(_)) { READ } else { WRITE };
        let (proof, actor) = match authorize_named(request, env, db, target, names).await? {
            Ok(identity) => identity,
            Err(response) => return Ok(response),
        };
        let scope = self.scope();
        let grant = Grant {
            project: target,
            proof: &proof,
            actor: &actor,
            scope,
            has_jwt: false,
            names: Some(names),
            trusted: false,
        };
        match self {
            Self::List => list(request, db, &grant).await,
            Self::Get(number) => get(db, &grant, number).await,
            Self::Create => write(request, db, &grant, Change::Create).await,
            Self::Update(number) => write(request, db, &grant, Change::Update(number)).await,
            Self::Delete(number) => write(request, db, &grant, Change::Delete(number)).await,
        }
    }
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Create,
    Update(&'a str),
    Delete(&'a str),
}

/// The reference slices with a `null` limit, so a list without a `limit`
/// query returns every stored number up to `APP_LIMIT_COUNT`.
async fn list(request: &Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let (offset, limit, include_total) = match pagination(request, LIMIT) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let Some(project) = grant.read(db).await? else {
        return grant.denied(db).await;
    };
    let auth: Value = serde_json::from_str(&project.auth_policy)?;
    let numbers = auth["mockNumbers"].as_array().cloned().unwrap_or_default();
    let total = if include_total { numbers.len() } else { 0 };
    let documents = numbers.iter().skip(offset).take(limit).map(model).collect::<Vec<_>>();
    private_json(&json!({"total": total, "mockNumbers": documents}))
}

async fn get(db: &D1Database, grant: &Grant<'_>, raw: &str) -> Result<Response> {
    let number = normalize(raw);
    if !valid_phone(&number) {
        return invalid_parameter("number", PHONE_ERROR);
    }
    let Some(project) = grant.read(db).await? else {
        return grant.denied(db).await;
    };
    let auth: Value = serde_json::from_str(&project.auth_policy)?;
    match find(&auth, &number) {
        Some(entry) => private_json(&model(entry)),
        None => not_found(),
    }
}

async fn write(request: &mut Request, db: &D1Database, grant: &Grant<'_>, change: Change<'_>) -> Result<Response> {
    let input = if matches!(change, Change::Delete(_)) {
        // The reference never reads a payload on delete.
        Map::new()
    } else {
        let fields: &[&str] = if matches!(change, Change::Create) { &["number", "otp"] } else { &["otp"] };
        match input_named_fields(request, fields, 16_384).await? {
            Ok(input) => input,
            Err(response) => return Ok(response),
        }
    };
    let number = match change {
        Change::Create => match input.get("number").and_then(Value::as_str).map(normalize) {
            Some(number) if valid_phone(&number) => number,
            Some(_) => return invalid_parameter("number", PHONE_ERROR),
            None => {
                return http::error(400, "general_argument_invalid", "Param \"number\" is not optional.");
            }
        },
        Change::Update(raw) | Change::Delete(raw) => normalize(raw),
    };
    if !valid_phone(&number) {
        return invalid_parameter("number", PHONE_ERROR);
    }
    let otp = match change {
        Change::Delete(_) => None,
        _ => match input.get("otp").and_then(Value::as_str) {
            Some(otp) if otp.len() == 6 && otp.bytes().all(|byte| byte.is_ascii_digit()) => Some(otp),
            Some(_) => {
                return invalid_parameter(
                    "otp",
                    "Value must be a valid string and at least 6 chars and no longer than 6 chars, and only contain numbers",
                );
            }
            None => return http::error(400, "general_argument_invalid", "Param \"otp\" is not optional."),
        },
    };

    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let mut auth: Value = serde_json::from_str(&project.auth_policy)?;
        if !auth["mockNumbers"].is_array() {
            if !matches!(change, Change::Create) {
                return not_found();
            }
            auth["mockNumbers"] = json!([]);
        }
        let numbers = auth["mockNumbers"].as_array_mut().expect("mock number array ensured");
        let stamp = iso(Date::now().as_millis() as i64)?;
        let (response, audit, event) = match change {
            Change::Create => {
                if numbers.len() >= LIMIT {
                    return http::error(
                        400,
                        "mock_number_limit_exceeded",
                        "The maximum number of mock phones for this project has been reached.",
                    );
                }
                if numbers.iter().any(|entry| entry["phone"].as_str() == Some(&number)) {
                    return http::error(
                        409,
                        "mock_number_already_exists",
                        "Mock number with the requested number already exists. Try again with a different number. or update OTP of existing mock number.",
                    );
                }
                let entry = json!({"phone": number, "otp": otp, "$createdAt": stamp, "$updatedAt": stamp});
                numbers.push(entry.clone());
                (model(&entry), "project.mock-phone.create", format!("mock-phones.{number}.create"))
            }
            Change::Update(_) => {
                let Some(index) = numbers.iter().position(|entry| entry["phone"].as_str() == Some(&number)) else {
                    return not_found();
                };
                numbers[index]["otp"] = json!(otp);
                numbers[index]["$updatedAt"] = json!(stamp);
                let entry = numbers[index].clone();
                (model(&entry), "project.mock-phone.update", format!("mock-phones.{number}.update"))
            }
            Change::Delete(_) => {
                let Some(index) = numbers.iter().position(|entry| entry["phone"].as_str() == Some(&number)) else {
                    return not_found();
                };
                numbers.remove(index);
                (json!({"number": number}), "project.mock-phone.delete", format!("mock-phones.{number}.delete"))
            }
        };
        let encoded = auth.to_string();
        let names = grant.scopes()?;
        let update = db
            .prepare(format!(
                "UPDATE platform_projects SET auth_policy=?5,
                   project_metadata=json_set(project_metadata,'$.\"$updatedAt\"',?6)
                 WHERE id=?1 AND {GRANTED} AND auth_policy=?4 RETURNING id"
            ))
            .bind_refs(
                [grant.project, grant.proof, &names, &project.auth_policy, &encoded, &stamp].map(D1Type::Text).iter(),
            )?;
        let resource = format!("project.mock-phone/{number}");
        let payload = response.to_string();
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
            )
            .bind_refs(
                [grant.project, grant.actor, &event, audit, &resource, &payload, &stamp].map(D1Type::Text).iter(),
            )?;
        let results = db.batch(vec![update, outbox]).await?;
        if !results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing mock phone mutation result".into()))?
            .results::<Value>()?
            .is_empty()
        {
            return match change {
                Change::Delete(_) => Ok(Response::empty()?.with_status(204)),
                Change::Create => Ok(private_json(&response)?.with_status(201)),
                Change::Update(_) => private_json(&response),
            };
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

fn find<'a>(auth: &'a Value, number: &str) -> Option<&'a Value> {
    auth["mockNumbers"].as_array()?.iter().find(|entry| entry["phone"].as_str() == Some(number))
}

fn model(entry: &Value) -> Value {
    json!({
        "number": entry["phone"].as_str().unwrap_or_default(),
        "otp": entry["otp"].as_str().unwrap_or_default(),
        "$createdAt": entry["$createdAt"].as_str().unwrap_or_default(),
        "$updatedAt": entry["$updatedAt"].as_str().unwrap_or_default(),
    })
}

/// Path segments keep their percent escapes in the Worker request path, while
/// the reference server decodes route parameters before the `Phone` validator
/// runs. Decode first, then drop the visual separators the validator normalizes.
pub(super) fn normalize(value: &str) -> String {
    percent_decode_str(value)
        .decode_utf8_lossy()
        .chars()
        .filter(|character| !matches!(character, ' ' | '-' | '(' | ')' | '.'))
        .collect()
}

pub(super) fn valid_phone(value: &str) -> bool {
    crate::account::users::valid_phone(value)
}

pub(super) const PHONE_ERROR: &str = "Phone number must start with a '+' can have a maximum of fifteen digits.";

fn not_found() -> Result<Response> {
    http::error(404, "mock_number_not_found", "Mock number with the requested number could not be found.")
}
