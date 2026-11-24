use crate::databases::valid_id;
use crate::session::SessionUser;
use serde_json::Value;
use worker::Result;

pub fn format(action: &str, role: &str) -> String {
    format!(r#"{action}("{role}")"#)
}

pub fn parse(value: &str, allow_create: bool) -> Option<(&str, &str)> {
    let (action, role) = value.split_once("(\"")?;
    let role = role.strip_suffix("\")")?;
    if !(matches!(action, "read" | "update" | "delete" | "write") || allow_create && action == "create")
        || !valid_role(role)
    {
        return None;
    }
    Some((action, role))
}

pub(crate) fn valid_role(role: &str) -> bool {
    let (role, dimension) = role.split_once('/').map_or((role, None), |(role, dimension)| (role, Some(dimension)));
    let verified = dimension.is_none_or(|dimension| matches!(dimension, "verified" | "unverified"));
    match role.split_once(':') {
        None if role == "users" => verified,
        None => dimension.is_none() && matches!(role, "any" | "guests"),
        Some(("user", id)) => valid_id(id) && verified,
        Some(("team", id)) => {
            valid_id(id)
                && dimension.is_none_or(|value| {
                    !value.is_empty()
                        && value.len() <= 81
                        && value.as_bytes()[0].is_ascii_alphanumeric()
                        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
                })
        }
        Some(("member", id)) => valid_id(id) && dimension.is_none(),
        // The reference validates a label with `Label`, not `Key`: labels are
        // alphanumeric only, so `label:my-label` names nobody and is refused.
        Some(("label", label)) => valid_label(label) && dimension.is_none(),
        _ => false,
    }
}

fn valid_label(label: &str) -> bool {
    !label.is_empty() && label.len() <= 36 && label.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

pub fn caller_roles(session: Option<&SessionUser>) -> Result<Vec<String>> {
    let mut roles = vec!["any".to_owned()];
    if let Some(user) = session {
        let profile: Value = serde_json::from_str(&user.account_profile)?;
        // An organization key is a server credential: it gets the team roles
        // and `any`, but none of the user/verification/label roles the
        // reference omits for a key actor.
        if profile["$organizationKey"] == true {
            roles.extend(serde_json::from_str::<Vec<String>>(&user.membership_roles)?);
            return Ok(roles);
        }
        let verified = ["emailVerification", "phoneVerification"]
            .iter()
            .any(|field| profile.get(field).and_then(Value::as_bool) == Some(true));
        let dimension = if verified { "verified" } else { "unverified" };
        let individual = format!("user:{}", user.user_id);
        roles.extend([
            "users".to_owned(),
            format!("users/{dimension}"),
            format!("{individual}/{dimension}"),
            individual,
        ]);
        roles.extend(serde_json::from_str::<Vec<String>>(&user.membership_roles)?);
        if let Some(labels) = profile.get("labels").and_then(Value::as_array) {
            roles.extend(labels.iter().filter_map(Value::as_str).map(|label| format!("label:{label}")));
        }
    } else {
        roles.push("guests".to_owned());
    }
    Ok(roles)
}
