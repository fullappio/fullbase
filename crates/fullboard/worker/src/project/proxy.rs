mod dns;
mod edge;
mod jobs;
mod mutation;
mod transfer;

pub(crate) use edge::fetch as fetch_cloudflare;
pub(crate) use jobs::scheduled;

use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{GRANTED, Grant, private_json};
use crate::{
    access::Scope,
    account::{invalid_parameter, iso},
    catalog_page::{self, Page},
    collections::decode_id,
    compute_catalog,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers, origin,
    static_sites::error_view,
};

const DOMAIN_ROOTS: &[(&str, &[&str])] = &[
    ("_APP_DOMAIN_SITES", &["commit-", "branch-"]),
    ("_APP_DOMAIN_FUNCTIONS", &[]),
    ("_APP_DOMAIN_FUNCTIONS_FALLBACK", &[]),
];

#[derive(Clone, Copy)]
pub enum Route<'a> {
    List,
    Get(&'a str),
    Create(mutation::Kind),
    Delete(&'a str),
    Verify(&'a str),
    Update(&'a str, mutation::Kind),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "/v1/proxy/rules" {
            return (*method == Method::Get).then_some(Self::List);
        }
        let tail = path.strip_prefix("/v1/proxy/rules/").filter(|tail| !tail.is_empty())?;
        if let Some((id, action)) = tail.split_once('/') {
            if *method != Method::Patch || id.is_empty() {
                return None;
            }
            return match action {
                "status" | "verification" => Some(Self::Verify(id)),
                "api" => None,
                kind => mutation::Kind::parse(kind).map(|kind| Self::Update(id, kind)),
            };
        }
        match (method, tail) {
            (Method::Post, kind) => mutation::Kind::parse(kind).map(Self::Create),
            (Method::Get, id) => Some(Self::Get(id)),
            (Method::Delete, id) => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub(super) fn scope(&self) -> Scope {
        match self {
            Self::List | Self::Get(_) => Scope::RulesRead,
            Self::Create(_) | Self::Delete(_) | Self::Verify(_) | Self::Update(_, _) => Scope::RulesWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
    ) -> Result<Response> {
        let scopes = grant.scopes()?;
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        let id = match self {
            Self::List => return list(request, db, grant, &scopes).await,
            Self::Create(kind) => return create_rule(request, env, db, grant, &scopes, kind).await,
            Self::Get(id) | Self::Delete(id) | Self::Verify(id) | Self::Update(id, _) => id,
        };
        let Some(id) = decode_id(id).filter(|id| valid_id(id)) else {
            return invalid_parameter("ruleId", "Value must be a valid ID.");
        };
        match self {
            Self::Get(_) => get(db, grant, &scopes, &id).await,
            Self::Delete(_) => delete(db, grant, &scopes, &id).await,
            Self::Verify(_) => verify(env, db, grant, &scopes, &id).await,
            Self::Update(_, kind) => mutation::update(request, db, grant, &scopes, &id, kind).await,
            _ => unreachable!(),
        }
    }
}

async fn list(request: &Request, db: &D1Database, grant: &Grant<'_>, scopes: &str) -> Result<Response> {
    let source = format!(
        "SELECT sequence,cursor_key,domain,response,1 AS eligible
         FROM platform_proxy_rule_views WHERE project_id=?1 AND {GRANTED}"
    );
    match catalog_page::read(request, db, Catalog::ProxyRules, &source, &[grant.project, grant.proof, scopes], "Rule")
        .await?
    {
        Page::Rows { total, documents } => private_json(&json!({"total": total, "rules": documents})),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, grant: &Grant<'_>, scopes: &str, id: &str) -> Result<Response> {
    let row = db
        .prepare(format!(
            "SELECT response FROM platform_proxy_rule_views WHERE project_id=?1 AND cursor_key=?4 AND {GRANTED}"
        ))
        .bind_refs([grant.project, grant.proof, scopes, id].map(D1Type::Text).iter())?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(document) => private_json(&serde_json::from_str(&document)?),
        None => absent(db, grant).await,
    }
}

async fn create_rule(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    scopes: &str,
    kind: mutation::Kind,
) -> Result<Response> {
    let input = match mutation::fields(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(domain) = input.get("domain") else {
        return http::error(400, "general_bad_request", "Missing required parameter: \"domain\"");
    };
    let Some(domain) = domain.as_str().filter(|value| valid_domain(value)) else {
        return invalid_parameter("domain", "Value must be a valid domain");
    };
    let domain = domain.to_ascii_lowercase();
    let changes = match mutation::Amendment::read(kind, &input) {
        Ok(changes) => changes,
        Err(error) => return error.response(),
    };
    let owned = match disposition(env, &domain, &request.url()?) {
        Some(owned) => owned,
        None => {
            return http::error(
                400,
                "general_argument_invalid",
                "This domain name is not allowed. Please use a different domain.",
            );
        }
    };
    let target = match changes.target(db, grant.project, false).await? {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    let id = if origin::variable(env, "_APP_RULES_FORMAT").as_deref() == Some("md5") {
        format!("{:x}", Md5::digest(domain.as_bytes()))
    } else {
        identifiers::unique()?
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let mut document = json!({
        "$id": id,
        "$createdAt": stamp,
        "$updatedAt": stamp,
        "domain": domain,
        "type": kind.name(),
        "trigger": "manual",
        "redirectUrl": "",
        "redirectStatusCode": 301,
        "deploymentId": "",
        "deploymentResourceType": null,
        "deploymentResourceId": "",
        "deploymentVcsProviderBranch": "",
        "status": if owned { "verified" } else { "created" },
        "logs": "",
        "renewAt": "",
        "expireAt": "",
        "certificateStatus": "",
        "records": []
    });
    let mut metadata = json!({
        "owner": if owned { "Appwrite" } else { "" },
        "nativeHostname": i32::from(!owned),
    });
    changes.apply(&target, &mut document, &mut metadata);
    let metadata = metadata.to_string();
    let stored = document.to_string();
    mutation::unverified(&mut document);
    let payload = document.to_string();
    let current_parent = compute_catalog::still_current(9);
    let write = db
        .prepare(format!(
            "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,document,metadata)
             SELECT ?1,?4,?5,?6,?7,?8
             WHERE {GRANTED} AND {current_parent} AND NOT EXISTS (
                 SELECT 1 FROM platform_proxy_hostname_reservations WHERE domain=?5 AND (?6=1 OR orphaned=0)
             )
             ON CONFLICT DO NOTHING RETURNING id"
        ))
        .bind_refs(
            [
                D1Type::Text(grant.project),
                D1Type::Text(grant.proof),
                D1Type::Text(scopes),
                D1Type::Text(&id),
                D1Type::Text(&domain),
                D1Type::Integer(i32::from(owned)),
                D1Type::Text(&stored),
                D1Type::Text(&metadata),
                target.anchor.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]
            .iter(),
        )?;
    let rows = db.batch(vec![write, event(db, grant, &id, "create", &stamp, &payload)?]).await?;
    if rows[0].results::<Value>()?.is_empty() {
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        let rule = transfer::Rule {
            id: &id,
            domain: &domain,
            owned,
            stored: &stored,
            metadata: &metadata,
            anchor: target.anchor.as_deref(),
            payload: &payload,
            stamp: &stamp,
        };
        if !transfer::replace(env, db, grant, scopes, rule).await? {
            if grant.read(db).await?.is_none() {
                return grant.denied(db).await;
            }
            if let Some(anchor) = target.anchor.as_deref()
                && db
                    .prepare(format!("SELECT 1 AS present WHERE {}", compute_catalog::still_current(2)))
                    .bind_refs([grant.project, anchor].map(D1Type::Text).iter())?
                    .first::<u8>(Some("present"))
                    .await?
                    .is_none()
            {
                return mutation::conflict();
            }
            return http::error(
                409,
                "rule_already_exists",
                "Domain is already used. Please try again with a different domain.",
            );
        }
    }
    if !owned {
        match edge::Edge::from_env(env) {
            Ok(Some(edge)) => {
                if let Err(error) = jobs::reconcile(env, db, &edge, &domain).await {
                    worker::console_error!("Custom hostname creation will be retried: {error}");
                }
                let response = get(db, grant, scopes, &id).await?;
                return if response.status_code() == 200 { Ok(response.with_status(201)) } else { Ok(response) };
            }
            Ok(None) => (),
            Err(error) => worker::console_error!("Custom hostname provisioning is unavailable: {error}"),
        }
    }
    Ok(mutation::mutation_response(document)?.with_status(201))
}

#[derive(Deserialize)]
struct Verification {
    domain: String,
    document: String,
    owned: u8,
    active: u8,
    last_refresh_ms: Option<i64>,
}

async fn verify(env: &Env, db: &D1Database, grant: &Grant<'_>, scopes: &str, id: &str) -> Result<Response> {
    let args = [grant.project, grant.proof, scopes, id].map(D1Type::Text);
    let rule = db.prepare(format!(
        "SELECT domain,document,coalesce(json_extract(metadata,'$.owner')='Appwrite',0) AS owned,
                (SELECT last_refresh_ms FROM platform_proxy_hostnames h WHERE h.domain=platform_proxy_rules.domain) AS last_refresh_ms,
                (route_enabled=1 AND (edge_valid_until_ms IS NULL OR edge_valid_until_ms>unixepoch('subsec')*1000)) AS active
         FROM platform_proxy_rules WHERE project_id=?1 AND id=?4 AND {GRANTED}"
    )).bind_refs(args.iter())?.first::<Verification>(None).await?;
    let Some(rule) = rule else { return absent(db, grant).await };
    let previous: Value = serde_json::from_str(&rule.document)?;
    let now = Date::now().as_millis() as i64;
    let retryable = matches!(previous["certificateStatus"].as_str(), Some("failed" | "blocked" | "expiring"))
        || previous["expireAt"]
            .as_str()
            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
            .is_some_and(|date| date.timestamp_millis() <= now);
    if rule.owned != 0 || (rule.active != 0 && !retryable) {
        return private_json(&previous);
    }
    if retryable && rule.last_refresh_ms.is_some_and(|last| now - last < jobs::REFRESH_COOLDOWN) {
        return http::error(
            429,
            "general_rate_limit_exceeded",
            "A certificate renewal for this rule was requested in the last 15 minutes. Try again later.",
        );
    }
    let Some(edge) = edge::Edge::from_env(env)? else {
        return http::error(503, "general_service_unavailable", "Cloudflare domain verification is unavailable.");
    };
    let recorded = db
        .prepare(format!(
            "INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id,refresh_seq,requested_by)
         SELECT domain,project_id,id,1,?5 FROM platform_proxy_rules WHERE project_id=?1 AND id=?4 AND {GRANTED}
         ON CONFLICT(domain) DO UPDATE SET
             refresh_seq=platform_proxy_hostnames.refresh_seq+1,next_check_ms=0,requested_by=excluded.requested_by
         WHERE platform_proxy_hostnames.project_id=excluded.project_id
             AND platform_proxy_hostnames.rule_id=excluded.rule_id AND platform_proxy_hostnames.delete_requested=0
         RETURNING claim_id"
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(grant.actor)]))?
        .first::<String>(Some("claim_id"))
        .await?;
    if recorded.is_none() {
        return absent(db, grant).await;
    }
    if let Err(error) = jobs::reconcile(env, db, &edge, &rule.domain).await {
        worker::console_error!("Custom hostname verification will be retried: {error}");
        return http::error(
            503,
            "general_service_unavailable",
            "Cloudflare domain verification is temporarily unavailable.",
        );
    }
    let updated = db
        .prepare(format!(
            "SELECT response FROM platform_proxy_rule_views WHERE project_id=?1 AND cursor_key=?4 AND {GRANTED}"
        ))
        .bind_refs(args.iter())?
        .first::<String>(Some("response"))
        .await?;
    let Some(updated) = updated else { return absent(db, grant).await };
    let document: Value = serde_json::from_str(&updated)?;
    if document["status"] == "unverified"
        && let Some(log) = document["logs"].as_str().filter(|value| !value.is_empty())
    {
        return http::error(400, "rule_verification_failed", log);
    }
    private_json(&document)
}

async fn delete(db: &D1Database, grant: &Grant<'_>, scopes: &str, id: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let write = db
        .prepare(format!("DELETE FROM platform_proxy_rules WHERE project_id=?1 AND id=?4 AND {GRANTED} RETURNING id"))
        .bind_refs([grant.project, grant.proof, scopes, id].map(D1Type::Text).iter())?;
    let rows = db.batch(vec![write, event(db, grant, id, "delete", &stamp, &json!({"$id": id}).to_string())?]).await?;
    if rows[0].results::<Value>()?.is_empty() {
        return absent(db, grant).await;
    }
    Ok(Response::empty()?.with_status(204))
}

async fn absent(db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    http::error(
        404,
        "rule_not_found",
        "Rule with the requested ID could not be found. Please check if the ID provided is correct or if the rule actually exists.",
    )
}

fn event(
    db: &D1Database,
    grant: &Grant<'_>,
    id: &str,
    action: &str,
    stamp: &str,
    payload: &str,
) -> Result<D1PreparedStatement> {
    let event = format!("rules.{id}.{action}");
    let audit = format!("rule.{action}");
    let resource = format!("rule/{id}");
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
    )
    .bind_refs([grant.project, grant.actor, &event, &audit, &resource, payload, stamp].map(D1Type::Text).iter())
}

pub(crate) fn valid_domain(value: &str) -> bool {
    value.len() <= 253
        && value.split_once('.').is_some()
        && value.parse::<std::net::IpAddr>().is_err()
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub(crate) fn disposition(env: &Env, domain: &str, url: &Url) -> Option<bool> {
    if origin::deployment_hosts(env, url).iter().any(|value| value.eq_ignore_ascii_case(domain)) {
        return None;
    }
    for name in ["_APP_CUSTOM_DOMAIN_DENY_LIST", "_APP_CONSOLE_HOSTNAMES"] {
        let values = origin::variable(env, name).unwrap_or_default();
        if values.split(',').any(|value| value.trim().eq_ignore_ascii_case(domain)) {
            return None;
        }
    }
    let mut owned = false;
    for (variable, reserved) in DOMAIN_ROOTS {
        let roots = origin::variable(env, variable).unwrap_or_default();
        for root in roots.split(',').map(str::trim).filter(|root| !root.is_empty()) {
            let root = root.to_ascii_lowercase();
            if domain == root {
                return None;
            }
            if let Some(label) = domain.strip_suffix(&root).and_then(|prefix| prefix.strip_suffix('.')) {
                if label.contains('.') || reserved.iter().any(|prefix| label.starts_with(prefix)) {
                    return None;
                }
                owned = true;
            }
        }
    }
    Some(owned)
}

pub(crate) async fn allows_origin(env: &Env, db: &D1Database, domain: &str, target: &str, admin: bool) -> Result<bool> {
    let project = db
        .prepare(
            "SELECT project_id FROM platform_proxy_rules WHERE domain=?1 AND route_enabled=1
             AND (edge_valid_until_ms IS NULL OR edge_valid_until_ms>unixepoch('subsec')*1000)",
        )
        .bind_refs([&D1Type::Text(domain)])?
        .first::<String>(Some("project_id"))
        .await?;
    let Some(project) = project else {
        return Ok(false);
    };
    let trusted = origin::variable(env, "_APP_CONSOLE_TRUSTED_PROJECTS")
        .is_some_and(|projects| projects.split(',').map(str::trim).any(|id| id == project));
    Ok(trusted || (!admin && project == target))
}

#[derive(Deserialize)]
struct HostRoute {
    kind: Option<String>,
    active: u8,
    url: Option<String>,
    status: Option<u16>,
    deployment_id: Option<String>,
    deployment_resource_type: Option<String>,
    disabled: u8,
}

/// The deployment base domains the router refuses to serve as a host
/// (`_APP_DOMAIN_FUNCTIONS_FALLBACK`, `_APP_DOMAIN_FUNCTIONS`, `_APP_DOMAIN_SITES`).
fn reserved_domains(env: &Env) -> Vec<String> {
    ["_APP_DOMAIN_FUNCTIONS_FALLBACK", "_APP_DOMAIN_FUNCTIONS", "_APP_DOMAIN_SITES"]
        .into_iter()
        .filter_map(|name| origin::variable(env, name))
        .flat_map(|value| value.split(',').map(|domain| domain.trim().to_ascii_lowercase()).collect::<Vec<_>>())
        .filter(|domain| !domain.is_empty())
        .collect()
}

pub(crate) async fn route_host(request: &Request, env: &Env) -> Result<Option<Response>> {
    let url = request.url()?;
    let Some(request_host) = url.host_str() else {
        return Ok(None);
    };
    if url.path().starts_with("/.well-known/acme-challenge") {
        return Ok(None);
    }
    let db = env.d1("PLATFORM")?;
    let preview_host = crate::static_sites::preview_hostname(request, env, &db).await;
    let host = preview_host.as_deref().unwrap_or(request_host);
    if !valid_domain(host)
        || (preview_host.is_none() && origin::deployment_hosts(env, &url).iter().any(|name| name == host))
    {
        return Ok(None);
    }
    // general.php:111-128: the reserved deployment base domains are never
    // served, even by a rule that claims one.
    let reserved = reserved_domains(env);
    if reserved.iter().any(|domain| domain == host) {
        return error_view::router_error(
            request,
            env,
            403,
            "general_access_forbidden",
            "This domain cannot be used for security reasons. Please use any subdomain instead.",
            &[],
        )
        .await
        .map(Some);
    }
    let route = db
        .prepare(
            "SELECT json_extract(rule.document,'$.type') AS kind,
                    (route_enabled=1 AND (edge_valid_until_ms IS NULL OR edge_valid_until_ms>unixepoch('subsec')*1000)) AS active,
                    json_extract(rule.document,'$.redirectUrl') AS url,
                    json_extract(rule.document,'$.redirectStatusCode') AS status,
                    json_extract(rule.document,'$.deploymentId') AS deployment_id,
                    json_extract(rule.document,'$.deploymentResourceType') AS deployment_resource_type,
                    coalesce(json_extract(project.services,'$.proxy')=0,0) AS disabled
             FROM platform_proxy_rules rule JOIN platform_projects project ON project.id=rule.project_id
             WHERE rule.domain=?1
             UNION ALL SELECT NULL,0,NULL,NULL,NULL,NULL,0 FROM platform_proxy_hostnames WHERE domain=?1 AND delete_requested=1
             LIMIT 1",
        )
        .bind_refs([&D1Type::Text(host)])?
        .first::<HostRoute>(None)
        .await?;
    let Some(route) = route else {
        // general.php:138-146: a host under a reserved domain that no rule
        // claims is not connected to anything; any other host is the API.
        if reserved.iter().any(|domain| host.ends_with(domain.as_str())) {
            let start = error_view::Cta {
                label: "Start with this domain".to_owned(),
                url: crate::static_sites::console_url(env),
            };
            return error_view::router_error(
                request,
                env,
                404,
                "rule_not_found",
                "This domain is not connected to any Appwrite resources. Visit domains tab under function/site settings to configure it.",
                &[start],
            )
            .await
            .map(Some);
        }
        return Ok(None);
    };
    // The router's own errors carry the HTML error view off the API paths
    // (general.php `router()`, `view: $errorView`).
    if route.active == 0 {
        return error_view::router_error(
            request,
            env,
            404,
            "rule_not_found",
            "This domain is not connected to any Appwrite resources.",
            &[],
        )
        .await
        .map(Some);
    }
    if route.disabled != 0 {
        let denial = crate::access::Denial::ServiceDisabled.response()?;
        return error_view::convert(request, env, denial).await.map(Some);
    }
    if route.kind.as_deref() == Some("deployment") {
        if route.deployment_id.as_deref().is_none_or(str::is_empty) {
            return crate::static_sites::missing_deployment(request, env, &db, host).await.map(Some);
        }
        if route.deployment_resource_type.as_deref() == Some("site") {
            return crate::static_sites::respond(request, env, &db, &url, host).await.map(Some);
        }
        if route.deployment_resource_type.as_deref() == Some("function") {
            return crate::compute_runtime::function_domain(request, env, &db, &url, host).await.map(Some);
        }
        return error_view::router_error(
            request,
            env,
            501,
            "general_service_unavailable",
            "Cloudflare deployment execution is not available for this rule.",
            &[],
        )
        .await
        .map(Some);
    }
    if route.kind.as_deref() != Some("redirect") {
        return Ok(None);
    }
    let target = route.url.as_deref().unwrap_or_default();
    let status = route.status.unwrap_or(301);
    if !mutation::valid_redirect(target) || !matches!(status, 301 | 302 | 307 | 308) {
        return Err(worker::Error::RustError("invalid stored proxy redirect".into()));
    }
    let mut response = Response::empty()?.with_status(status);
    response.headers_mut().set("Location", target)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(Some(response))
}
