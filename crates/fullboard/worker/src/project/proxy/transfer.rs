use serde::Deserialize;
use serde_json::json;
use worker::{
    Env, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, dns, edge::Edge};
use crate::compute_catalog;

pub(super) struct Rule<'a> {
    pub(super) id: &'a str,
    pub(super) domain: &'a str,
    pub(super) owned: bool,
    pub(super) stored: &'a str,
    pub(super) metadata: &'a str,
    pub(super) anchor: Option<&'a str>,
    pub(super) payload: &'a str,
    pub(super) stamp: &'a str,
}

#[derive(Deserialize)]
struct PriorRule {
    id: String,
    project_id: String,
    ownership_token: String,
}

pub(super) async fn replace(
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    scopes: &str,
    rule: Rule<'_>,
) -> Result<bool> {
    let previous = db
        .prepare(
            "SELECT id,project_id,ownership_token FROM platform_proxy_rules
             WHERE domain=?1 AND project_id<>?2",
        )
        .bind_refs([rule.domain, grant.project].map(D1Type::Text).iter())?
        .first::<PriorRule>(None)
        .await?;
    let Some(previous) = previous else { return Ok(false) };
    let Some(edge) = Edge::from_env(env)? else { return Ok(false) };
    match dns::assigned_to(&edge, rule.domain, grant.project).await {
        Ok(true) => (),
        Ok(false) => return Ok(false),
        Err(error) => {
            worker::console_error!("Could not verify DNS ownership for a custom hostname transfer: {error}");
            return Ok(false);
        }
    }

    let current_parent = compute_catalog::still_current(11);
    let write = db
        .prepare(format!(
            "UPDATE platform_proxy_rules SET
            sequence=(SELECT max(sequence)+1 FROM platform_proxy_rules),
            project_id=?1,id=?7,route_enabled=?8,document=?9,
            metadata=?10,
            ownership_token=lower(hex(randomblob(16))),edge_valid_until_ms=NULL
         WHERE domain=?4 AND project_id=?5 AND ownership_token=?6 AND {GRANTED} AND {current_parent}
            AND NOT EXISTS (SELECT 1 FROM platform_proxy_rules other WHERE other.id=?7 AND other.domain<>?4)
            AND NOT EXISTS (
                SELECT 1 FROM platform_proxy_hostnames h WHERE h.domain=?4
                    AND (h.delete_requested=1 OR h.rule_id<>platform_proxy_rules.id OR h.project_id<>?5
                         OR h.lease_until_ms>unixepoch('subsec')*1000)
            )
         RETURNING id"
        ))
        .bind_refs(
            [
                D1Type::Text(grant.project),
                D1Type::Text(grant.proof),
                D1Type::Text(scopes),
                D1Type::Text(rule.domain),
                D1Type::Text(&previous.project_id),
                D1Type::Text(&previous.ownership_token),
                D1Type::Text(rule.id),
                D1Type::Integer(i32::from(rule.owned)),
                D1Type::Text(rule.stored),
                D1Type::Text(rule.metadata),
                rule.anchor.map_or(D1Type::Null, D1Type::Text),
            ]
            .iter(),
        )?;
    let old_event = format!("rules.{}.delete", previous.id);
    let old_resource = format!("rule/{}", previous.id);
    let old_payload = json!({"$id": previous.id}).to_string();
    let new_event = format!("rules.{}.create", rule.id);
    let new_resource = format!("rule/{}", rule.id);
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,'',?2,'rule.delete',?3,?4,?5 WHERE changes()=1
         UNION ALL
         SELECT ?6,?7,?8,'rule.create',?9,?10,?5 WHERE changes()=1",
        )
        .bind_refs(
            [
                previous.project_id.as_str(),
                &old_event,
                &old_resource,
                &old_payload,
                rule.stamp,
                grant.project,
                grant.actor,
                &new_event,
                &new_resource,
                rule.payload,
            ]
            .map(D1Type::Text)
            .iter(),
        )?;
    let results = db.batch(vec![write, outbox]).await?;
    Ok(!results[0].results::<serde_json::Value>()?.is_empty())
}
