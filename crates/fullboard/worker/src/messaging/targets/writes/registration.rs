use serde_json::{Value, json};
use worker::{Result, d1::D1Type};

use super::{Change, Failure, Fields, Mutation, Snapshot};

pub(super) async fn register(
    mutation: &Mutation<'_>,
    snapshot: &Snapshot,
    mut targets: Vec<Value>,
    id: &str,
    fields: &Fields,
) -> Result<std::result::Result<Change, Failure>> {
    let identifier = fields.identifier.as_deref().expect("validated identifier");
    let routed = if fields.provider_id.is_none() { apns(mutation, fields).await? } else { None };
    let provider = fields.provider_id.as_deref().or(routed.as_deref());
    let bindings: Vec<String> = serde_json::from_str(&snapshot.session_targets)?;
    let siblings = targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| {
            let provider_id = target["providerId"].as_str().filter(|id| !id.is_empty());
            if target["providerType"] == "push"
                && target["$id"].as_str().is_some_and(|id| bindings.iter().any(|bound| bound == id))
                && (provider_id == provider || routed.is_some() && provider_id.is_none())
            {
                Some(index)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    let reused = siblings
        .iter()
        .copied()
        .find(|index| targets[*index]["identifier"] == identifier)
        .or_else(|| siblings.first().copied());
    let name = snapshot.device_name();
    let selected = if let Some(index) = reused {
        for sibling in siblings {
            if sibling != index {
                targets[sibling]["expired"] = json!(true);
            }
        }
        let target = &mut targets[index];
        target["identifier"] = json!(identifier);
        target["expired"] = json!(false);
        target["name"] = json!(name);
        target["$updatedAt"] = json!(mutation.stamp);
        if let Some(provider) = routed {
            target["providerId"] = json!(provider);
        }
        target["$id"].as_str().expect("stored target ID").to_owned()
    } else {
        targets.push(mutation.model(id, "push", identifier, provider, &name));
        id.to_owned()
    };
    Ok(Ok(Change {
        id: selected,
        requested_id: Some(id.into()),
        identifier: Some(identifier.into()),
        targets,
        session_binding: reused.is_none() && !mutation.session.is_empty(),
    }))
}

pub(super) async fn apns(mutation: &Mutation<'_>, fields: &Fields) -> Result<Option<String>> {
    if fields.bundle.is_empty() {
        return Ok(None);
    }
    let sandbox = match fields.environment.as_str() {
        "sandbox" => D1Type::Integer(1),
        "production" => D1Type::Integer(0),
        _ => D1Type::Null,
    };
    mutation
        .db
        .prepare(
            "SELECT id FROM platform_messaging_provider_catalog
         WHERE project_id=?1 AND provider='apns' AND channel='push' AND enabled=1 AND apns_bundle=?2
          AND (?3 IS NULL OR sandbox=?3) ORDER BY sequence LIMIT 1",
        )
        .bind_refs([D1Type::Text(&mutation.grant.project), D1Type::Text(&fields.bundle), sandbox].iter())?
        .first(Some("id"))
        .await
}
