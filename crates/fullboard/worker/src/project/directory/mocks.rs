use serde_json::{Value, json};
use worker::{
    Date, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Project, owned, project_model, require_writer};
use crate::{
    account::{input_with_limit, invalid_parameter, iso},
    http,
    project::{mocks, model::Format, private_json},
    session::SessionUser,
};
use worker::Request;

pub(super) async fn update(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    raw: &str,
    format: Format,
) -> Result<Response> {
    let body = match input_with_limit::<Value>(request, 16_384).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let Some(numbers) = body.get("numbers").and_then(Value::as_array) else {
        return http::error(400, "general_argument_invalid", "Param \"numbers\" is not optional.");
    };
    if numbers.len() > 10 {
        return invalid_parameter("numbers", "Value must be an array with no more than 10 items");
    }
    let mut entries = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for number in numbers {
        let Some(phone) = number.get("phone").and_then(Value::as_str) else {
            return invalid_parameter(
                "numbers",
                "Invalid payload structure. Please check the \"phone\" and \"otp\" fields",
            );
        };
        let phone = mocks::normalize(phone);
        if !mocks::valid_phone(&phone) {
            return invalid_parameter("numbers", mocks::PHONE_ERROR);
        }
        let Some(otp) = number.get("otp").and_then(Value::as_str) else {
            return invalid_parameter(
                "numbers",
                "Invalid payload structure. Please check the \"phone\" and \"otp\" fields",
            );
        };
        if otp.len() != 6 || !otp.bytes().all(|byte| byte.is_ascii_digit()) {
            return invalid_parameter("numbers", "Invalid OTP. Please make sure the OTP is a 6 digit number");
        }
        if !seen.insert(phone.clone()) {
            return http::error(400, "general_bad_request", "Duplicate phone numbers are not allowed.");
        }
        entries.push(json!({"phone": phone, "otp": otp}));
    }
    let project = match owned(db, raw).await? {
        Ok(project) => project,
        Err(response) => return Ok(response),
    };
    if let Err(response) = require_writer(db, user, &project.team).await? {
        return Ok(response);
    }
    let mut current = project.project;
    for _ in 0..4 {
        let mut auth: Value = serde_json::from_str(&current.auth_policy)?;
        auth["mockNumbers"] = Value::Array(entries.clone());
        let encoded = auth.to_string();
        if encoded.chars().count() > 16_384 {
            return http::error(
                400,
                "general_argument_invalid",
                "Invalid document structure: Attribute \"auths\" has invalid type. Value must be a valid string and no longer than 16384 chars",
            );
        }
        let stamp = iso(Date::now().as_millis() as i64)?;
        let update = db
            .prepare(
                "UPDATE platform_projects SET auth_policy=?3,
                   project_metadata=json_set(project_metadata,'$.\"$updatedAt\"',?4)
                 WHERE id=?1 AND auth_policy=?2
                 RETURNING id,display_name,auth_policy,services,project_metadata,
                   rest_enabled,graphql_enabled,account_enabled,locale_enabled",
            )
            .bind_refs(
                [
                    D1Type::Text(&current.id),
                    D1Type::Text(&current.auth_policy),
                    D1Type::Text(&encoded),
                    D1Type::Text(&stamp),
                ]
                .iter(),
            )?;
        let results = db.batch(vec![update]).await?;
        if let Some(project) = results[0].results::<Project>()?.into_iter().next() {
            return private_json(&json!(project_model(&project, format)?));
        }
        current = match owned(db, raw).await? {
            Ok(project) => project.project,
            Err(response) => return Ok(response),
        };
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}
