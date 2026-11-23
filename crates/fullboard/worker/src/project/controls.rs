use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    COLUMNS, GRANTED, Grant,
    model::{AUTH_METHODS, Format, OPTIONAL_SERVICES, PROTOCOLS},
};
use crate::{
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    http,
};

#[derive(Clone, Copy)]
pub enum Control<'a> {
    Auth(&'a str),
    Service(Option<&'a str>),
    Protocol(Option<&'a str>),
}

impl<'a> Control<'a> {
    pub(super) fn current(path: &'a str) -> Option<Self> {
        let (group, id) = path.strip_prefix("/v1/project/")?.split_once('/')?;
        match group {
            "auth-methods" => Some(Self::Auth(segment(id)?)),
            "services" => Some(Self::Service(Some(segment(id.strip_suffix("/status").unwrap_or(id))?))),
            "protocols" => Some(Self::Protocol(Some(segment(id.strip_suffix("/status").unwrap_or(id))?))),
            _ => None,
        }
    }

    pub(super) fn legacy(action: &'a str) -> Option<Self> {
        match action {
            "api" => Some(Self::Protocol(None)),
            "service" => Some(Self::Service(None)),
            _ => Some(Self::Auth(segment(action.strip_prefix("auth/")?)?)),
        }
    }

    pub(super) async fn update(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        format: Format,
    ) -> Result<Response> {
        let (path_id, field, legacy_field, group, event_group, legacy_version) = match self {
            Self::Auth(id) => (Some(id), "methodId", "method", "authMethods", "authMethod", (1, 9, 2)),
            Self::Service(id) => (id, "serviceId", "service", "services", "services", (1, 9, 1)),
            Self::Protocol(id) => (id, "protocolId", "api", "protocols", "protocols", (1, 9, 1)),
        };
        let mut input = match input_named_fields(request, &[field, legacy_field, "enabled", "status"], 16_384).await? {
            Ok(input) => input,
            Err(response) => return Ok(response),
        };
        if format.before(legacy_version) {
            for (old, new) in [(legacy_field, field), ("status", "enabled")] {
                if let Some(value) = input.remove(old).filter(|value| !value.is_null()) {
                    input.insert(new.to_owned(), value);
                }
            }
        }
        let decoded = path_id.and_then(decode_id);
        if path_id.is_none() && !input.contains_key(field) {
            return http::error(400, "general_argument_invalid", &format!("Param \"{field}\" is not optional."));
        }
        let id = match path_id {
            Some(_) => decoded.as_deref(),
            None => input.get(field).and_then(Value::as_str),
        }
        .unwrap_or_default();
        let id = if id == "realtime" && matches!(self, Self::Protocol(_)) && format.before(legacy_version) {
            "websocket"
        } else {
            id
        };
        let auth_key = AUTH_METHODS.iter().find_map(|(name, key, _)| (*name == id).then_some(*key));
        let valid = match self {
            Self::Auth(_) => auth_key.is_some(),
            Self::Service(_) => OPTIONAL_SERVICES.contains(&id),
            Self::Protocol(_) => PROTOCOLS.contains(&id),
        };
        if !valid {
            let ids = match self {
                Self::Auth(_) => AUTH_METHODS.iter().map(|(id, _, _)| *id).collect::<Vec<_>>().join(", "),
                Self::Service(_) => OPTIONAL_SERVICES.join(", "),
                Self::Protocol(_) => PROTOCOLS.join(", "),
            };
            return invalid_parameter(field, &format!("Value must be one of ({ids})"));
        }
        let enabled = match input.get("enabled") {
            Some(Value::Bool(enabled)) => *enabled,
            None => {
                return http::error(400, "general_argument_invalid", "Param \"enabled\" is not optional.");
            }
            _ => return invalid_parameter("enabled", "Value must be a valid boolean"),
        };

        let scopes = grant.scopes()?;
        let event = format!("{event_group}.{id}.update");
        let audit = format!("project.{group}.{id}.update");
        let resource = format!("project.{group}/{}", grant.project);
        for _ in 0..4 {
            let Some(previous) = grant.read(db).await? else { return grant.denied(db).await };
            let stamp = iso(Date::now().as_millis() as i64)?;
            let mut project = previous.clone();
            let mut auth: Value = serde_json::from_str(&project.auth_policy)?;
            let mut services: Value = serde_json::from_str(&project.services)?;
            let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
            let flag = u8::from(enabled);
            match self {
                Self::Auth(_) => {
                    let ldap = &metadata["ldap"];
                    if id == "ldap"
                        && enabled
                        && (ldap["hosts"].as_array().is_none_or(Vec::is_empty)
                            || ldap["baseDn"].as_str().is_none_or(str::is_empty))
                    {
                        return http::error(
                            400,
                            "project_ldap_config_invalid",
                            "Configure LDAP hosts and base DN before enabling LDAP.",
                        );
                    }
                    auth[auth_key.expect("validated auth method")] = json!(enabled);
                    project.auth_policy = auth.to_string();
                    if project.auth_policy.chars().count() > 16_384 {
                        return http::error(
                            400,
                            "general_argument_invalid",
                            "Value for `auths` is too long. It must be at most 16384 characters.",
                        );
                    }
                }
                Self::Service(_) => {
                    services[id] = json!(enabled);
                    project.services = services.to_string();
                    match id {
                        "account" => project.account_enabled = flag,
                        "locale" => project.locale_enabled = flag,
                        _ => (),
                    }
                }
                Self::Protocol(_) => match id {
                    "rest" => project.rest_enabled = flag,
                    "graphql" => project.graphql_enabled = flag,
                    "websocket" => metadata["websocketEnabled"] = json!(enabled),
                    _ => unreachable!("validated protocol"),
                },
            }
            metadata["$updatedAt"] = json!(stamp);
            project.project_metadata = metadata.to_string();
            let strings = [
                grant.project,
                grant.proof,
                &scopes,
                &previous.auth_policy,
                &previous.services,
                &previous.project_metadata,
                &project.auth_policy,
                &project.services,
                &project.project_metadata,
            ];
            let flags =
                [project.rest_enabled, project.graphql_enabled, project.account_enabled, project.locale_enabled];
            let update = db
                .prepare(format!(
                    r#"UPDATE platform_projects SET auth_policy=?7,services=?8,project_metadata=?9,
                rest_enabled=?10,graphql_enabled=?11,account_enabled=?12,locale_enabled=?13
                WHERE id=?1 AND {GRANTED} AND auth_policy=?4 AND services=?5 AND project_metadata=?6
                RETURNING {COLUMNS}"#
                ))
                .bind_refs(
                    strings.map(D1Type::Text).iter().chain(flags.map(|flag| D1Type::Integer(i32::from(flag))).iter()),
                )?;
            let payload = project.view(&auth)?.to_string();
            let outbox = db.prepare("INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1")
                .bind_refs([grant.project, grant.actor, &event, &audit, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
            let batch = db.batch(vec![update, outbox]).await?;
            let result = batch
                .first()
                .ok_or_else(|| worker::Error::RustError("missing project control mutation result".into()))?;
            if !result.results::<Value>()?.is_empty() {
                return project.response(env, db, grant, &auth, format).await;
            }
        }
        http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
    }
}

fn segment(id: &str) -> Option<&str> {
    (!id.is_empty() && !id.contains('/')).then_some(id)
}
