use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use super::{
    dns,
    edge::{Edge, Hostname, failure, valid_id},
};
use crate::{account::iso, identifiers};

const MINUTE: i64 = 60_000;
pub(super) const REFRESH_COOLDOWN: i64 = 15 * MINUTE;
const ACTIVE_INTERVAL: i64 = 5 * MINUTE;
const VALID_FOR: i64 = 20 * MINUTE;
const LEASE: i64 = 2 * MINUTE;
const LEASE_MATCH: &str = "domain=?1 AND claim_id=?2 AND lease_id=?3";

#[derive(Deserialize)]
struct Job {
    domain: String,
    project_id: String,
    rule_id: String,
    claim_id: String,
    provider_id: Option<String>,
    delete_requested: u8,
    lease_id: String,
    create_started_ms: Option<i64>,
    refresh_seq: u32,
    processed_seq: u32,
    last_refresh_ms: Option<i64>,
    requested_by: String,
    failures: u8,
}

pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let Some(edge) = Edge::from_env(env)? else {
        return Ok(());
    };
    let db = env.d1("PLATFORM")?;
    let count = crate::origin::variable(env, "APP_PROXY_JOBS_PER_TICK")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(1, 128);
    for offset in (0..count).step_by(8) {
        let reconciled =
            futures_util::future::join_all((0..(count - offset).min(8)).map(|_| reconcile(env, &db, &edge, ""))).await;
        let mut claimed = false;
        for result in reconciled {
            match result {
                Ok(found) => claimed |= found,
                Err(error) => worker::console_error!("Custom hostname reconciliation failed: {error}"),
            }
        }
        if !claimed {
            break;
        }
    }
    Ok(())
}

pub(super) async fn reconcile(env: &Env, db: &D1Database, edge: &Edge, domain: &str) -> Result<bool> {
    let lease_id = identifiers::mutation_token()?;
    let now = now();
    let deadline = (now + LEASE).to_string();
    let time = now.to_string();
    let job = db
        .prepare(
            "UPDATE platform_proxy_hostnames SET lease_id=?1,lease_until_ms=CAST(?2 AS INTEGER)
         WHERE domain=(
            SELECT domain FROM platform_proxy_hostnames WHERE (?3='' OR domain=?3)
            AND next_check_ms<=CAST(?4 AS INTEGER) AND lease_until_ms<=CAST(?4 AS INTEGER)
            ORDER BY next_check_ms, delete_requested DESC, domain LIMIT 1
         )
         RETURNING domain,project_id,rule_id,claim_id,provider_id,delete_requested,lease_id,create_started_ms,
                   refresh_seq,processed_seq,last_refresh_ms,requested_by,failures",
        )
        .bind_refs([lease_id.as_str(), &deadline, domain, &time].map(D1Type::Text).iter())?
        .first::<Job>(None)
        .await?;
    let Some(job) = job else { return Ok(false) };
    match job.run(env, db, edge, now).await {
        Ok(()) => Ok(true),
        Err(error) => {
            job.release(db, now + MINUTE * (1 << job.failures.min(5)), false).await?;
            Err(error)
        }
    }
}

impl Job {
    fn arguments(&self) -> [D1Type<'_>; 3] {
        [&self.domain, &self.claim_id, &self.lease_id].map(|value| D1Type::Text(value))
    }

    async fn run(&self, env: &Env, db: &D1Database, edge: &Edge, now: i64) -> Result<()> {
        if self.delete_requested != 0 {
            return self.remove(db, edge, now).await;
        }
        let previous = db
            .prepare("SELECT document FROM platform_proxy_rules WHERE domain=?1 AND project_id=?2 AND id=?3")
            .bind_refs([&self.domain, &self.project_id, &self.rule_id].map(|value| D1Type::Text(value)).iter())?
            .first::<String>(Some("document"))
            .await?;
        let Some(previous) = previous else {
            return self.release(db, now, true).await;
        };
        let mut document: Value = serde_json::from_str(&previous)?;
        let stamp = iso(now)?;
        let inspection =
            dns::inspect(edge, env, &self.domain, &self.project_id, &self.claim_id, &document, &stamp).await?;
        document["records"] = json!(inspection.records);
        if let Some(log) = inspection.refusal {
            document["logs"] = json!(log);
            document["status"] = json!("unverified");
            return self.apply(db, document, &previous, &stamp, now, false, None).await;
        }
        let hostname = match self.hostname(db, edge, now).await? {
            Assignment::Managed(host) => host,
            Assignment::Occupied => {
                document["status"] = json!("unverified");
                document["logs"] =
                    json!("This hostname already exists in the Cloudflare zone and is not assigned to this rule.");
                return self.apply(db, document, &previous, &stamp, now, false, None).await;
            }
            Assignment::Deleted => return self.release(db, now, true).await,
        };
        let expiry = hostname
            .ssl
            .as_ref()
            .and_then(|ssl| ssl.expires_on.as_deref())
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|date| date.timestamp_millis());
        let hostname_status = hostname.status.as_deref().unwrap_or_default();
        let ssl_status = hostname.ssl.as_ref().and_then(|ssl| ssl.status.as_deref()).unwrap_or_default();
        let active = hostname_status == "active" && ssl_status == "active" && expiry.is_none_or(|time| now < time);
        let can_refresh =
            self.provider_id.as_deref() == Some(hostname.id.as_str()) && should_refresh(self, now, active);
        if can_refresh && self.prepare_refresh(db, now).await? {
            // Preserve the SSL configuration returned by Cloudflare; PATCH restarts DCV.
            edge.refresh(&hostname).await?;
        }
        let certificate = if hostname_status == "blocked" || hostname_status == "pending_blocked" {
            "blocked"
        } else if expiry.is_some_and(|expiry| expiry <= now) {
            "expiring"
        } else {
            match ssl_status {
                "active" => "issued",
                "expired" | "pending_expiration" => "expiring",
                "pending_validation" | "initializing" => "pending",
                "pending_issuance" | "pending_deployment" | "staging_deployment" => "processing",
                "" => "",
                status if status.ends_with("_timed_out") || status == "inactive" => "failed",
                _ => "unknown",
            }
        };
        document["status"] = json!(if active {
            "verified"
        } else if matches!(certificate, "failed" | "blocked" | "expiring") {
            "unverified"
        } else {
            "verifying"
        });
        let messages = hostname.verification_errors.iter().flatten().map(String::as_str).chain(
            hostname
                .ssl
                .iter()
                .flat_map(|ssl| ssl.validation_errors.iter().flatten().filter_map(|entry| entry.message.as_deref())),
        );
        document["logs"] = json!(if active {
            String::new()
        } else {
            messages.take(8).collect::<Vec<_>>().join("\n").chars().take(1000).collect::<String>()
        });
        document["certificateStatus"] = json!(certificate);
        document["renewAt"] = json!("");
        document["expireAt"] = json!(expiry.map(iso).transpose()?.unwrap_or_default());
        self.apply(db, document, &previous, &stamp, now, active, expiry).await
    }

    async fn hostname(&self, db: &D1Database, edge: &Edge, now: i64) -> Result<Assignment> {
        if let Some(id) = &self.provider_id
            && let Some(hostname) = edge.get(id).await?
        {
            self.check(&hostname, Some(id))?;
            return Ok(Assignment::Managed(hostname));
        }
        let hostname = match edge.find(&self.domain).await? {
            Some(hostname) if self.owns(&hostname, edge.tagged) => hostname,
            Some(_) => return Ok(Assignment::Occupied),
            None => {
                let stamp = now.to_string();
                let written = db
                    .prepare(format!(
                        "UPDATE platform_proxy_hostnames SET create_started_ms=CAST(?4 AS INTEGER)
                     WHERE {LEASE_MATCH} AND delete_requested=0 RETURNING claim_id"
                    ))
                    .bind_refs(self.arguments().iter().chain([&D1Type::Text(&stamp)]))?
                    .first::<String>(Some("claim_id"))
                    .await?;
                if written.is_none() {
                    return Ok(Assignment::Deleted);
                }
                edge.create(&self.domain, &self.claim_id).await?
            }
        };
        self.check(&hostname, None)?;
        if edge.tagged && !self.owns(&hostname, true) {
            return Err(failure("Cloudflare did not preserve the hostname claim marker"));
        }
        db.prepare(format!("UPDATE platform_proxy_hostnames SET provider_id=?4 WHERE {LEASE_MATCH}"))
            .bind_refs(self.arguments().iter().chain([&D1Type::Text(&hostname.id)]))?
            .run()
            .await?;
        Ok(Assignment::Managed(hostname))
    }

    fn check(&self, hostname: &Hostname, known: Option<&str>) -> Result<()> {
        if !valid_id(&hostname.id)
            || known.is_some_and(|id| hostname.id != id)
            || !hostname.hostname.eq_ignore_ascii_case(&self.domain)
        {
            return Err(failure("Cloudflare returned a different custom hostname"));
        }
        Ok(())
    }

    fn owns(&self, hostname: &Hostname, tagged: bool) -> bool {
        tagged
            && hostname.custom_metadata.as_ref().and_then(|metadata| metadata["fullboard_claim"].as_str())
                == Some(&self.claim_id)
    }

    async fn prepare_refresh(&self, db: &D1Database, now: i64) -> Result<bool> {
        let stamp = now.to_string();
        let lease = self.arguments();
        let row = db
            .prepare(format!(
                "UPDATE platform_proxy_hostnames SET last_refresh_ms=CAST(?4 AS INTEGER)
             WHERE {LEASE_MATCH} AND delete_requested=0 RETURNING claim_id"
            ))
            .bind_refs(lease.iter().chain([&D1Type::Text(&stamp)]))?
            .first::<String>(Some("claim_id"))
            .await?;
        Ok(row.is_some())
    }

    async fn remove(&self, db: &D1Database, edge: &Edge, now: i64) -> Result<()> {
        let hostname = if let Some(id) = &self.provider_id {
            let entry = edge.get(id).await?;
            if let Some(entry) = &entry {
                self.check(entry, Some(id))?;
            }
            entry
        } else if let Some(started) = self.create_started_ms {
            if now < started + LEASE {
                return self.release(db, started + LEASE, true).await;
            }
            let entry = edge.find(&self.domain).await?;
            if entry.as_ref().is_some_and(|hostname| !self.owns(hostname, edge.tagged)) {
                return Err(failure("Cannot safely remove an unbound Cloudflare custom hostname"));
            }
            entry
        } else {
            None
        };
        if let Some(hostname) = hostname {
            self.check(&hostname, None)?;
            let started = db
                .prepare(format!(
                    "UPDATE platform_proxy_hostnames SET delete_started=1
                 WHERE {LEASE_MATCH} AND delete_requested=1 AND lease_until_ms>unixepoch('subsec')*1000
                 RETURNING claim_id"
                ))
                .bind_refs(self.arguments().iter())?
                .first::<String>(Some("claim_id"))
                .await?;
            if started.is_none() {
                return Ok(());
            }
            edge.delete(&hostname.id).await?;
        }
        db.prepare(format!("DELETE FROM platform_proxy_hostnames WHERE {LEASE_MATCH} AND delete_requested=1"))
            .bind_refs(self.arguments().iter())?
            .run()
            .await?;
        Ok(())
    }

    async fn apply(
        &self,
        db: &D1Database,
        mut document: Value,
        previous: &str,
        stamp: &str,
        now: i64,
        active: bool,
        expires: Option<i64>,
    ) -> Result<()> {
        if document != serde_json::from_str::<Value>(previous)? {
            document["$updatedAt"] = json!(stamp);
        }
        let document = document.to_string();
        let boundary = now + VALID_FOR;
        let valid_until = expires.map_or(boundary, |expiry| expiry.min(boundary)).to_string();
        let alive = format!(
            "domain=?1 AND project_id=?2 AND id=?3 AND EXISTS (
                SELECT 1 FROM platform_proxy_hostnames WHERE domain=?1 AND claim_id=?4 AND lease_id=?5 AND delete_requested=0
             )"
        );
        let args = [&self.domain, &self.project_id, &self.rule_id, &self.claim_id, &self.lease_id]
            .map(|value| D1Type::Text(value));
        let change = db
            .prepare(format!(
                "UPDATE platform_proxy_rules SET document=?6,route_enabled=?7
             WHERE {alive} AND document=?8 AND (document<>?6 OR route_enabled<>?7)"
            ))
            .bind_refs(args.iter().chain([
                &D1Type::Text(&document),
                &D1Type::Integer(i32::from(active)),
                &D1Type::Text(previous),
            ]))?;
        let event = format!("rules.{}.update", self.rule_id);
        let resource = format!("rule/{}", self.rule_id);
        let actor = if self.refresh_seq > self.processed_seq { self.requested_by.as_str() } else { "" };
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'rule.update',?4,?5,?6 WHERE changes()=1",
            )
            .bind_refs(
                [self.project_id.as_str(), actor, &event, &resource, &document, stamp].map(D1Type::Text).iter(),
            )?;
        let expiry = db
            .prepare(format!(
                "UPDATE platform_proxy_rules SET edge_valid_until_ms=CASE WHEN ?6=1 THEN CAST(?7 AS INTEGER) END
             WHERE {alive} AND document=?8 AND route_enabled=?6"
            ))
            .bind_refs(args.iter().chain([
                &D1Type::Integer(i32::from(active)),
                &D1Type::Text(&valid_until),
                &D1Type::Text(&document),
            ]))?;
        let next = if active { now + ACTIVE_INTERVAL } else { now + MINUTE };
        db.batch(vec![change, outbox, expiry, self.release_query(db, next, true)?]).await?;
        Ok(())
    }

    async fn release(&self, db: &D1Database, next: i64, success: bool) -> Result<()> {
        self.release_query(db, next, success)?.run().await?;
        Ok(())
    }

    fn release_query(&self, db: &D1Database, next: i64, success: bool) -> Result<worker::d1::D1PreparedStatement> {
        let next = next.to_string();
        let processed = self.refresh_seq.to_string();
        let mode = if success { "0" } else { "min(failures+1,8)" };
        // Any request recorded during the lease gets its own reconciliation. A simultaneous
        // deletion already marked the domain due and must take precedence over renewal.
        db.prepare(format!(
            "UPDATE platform_proxy_hostnames SET lease_id=NULL,lease_until_ms=0,
                next_check_ms=CASE WHEN refresh_seq>CAST(?5 AS INTEGER) THEN 0
                                   WHEN delete_requested=1 AND ?6=0 THEN 0 ELSE CAST(?4 AS INTEGER) END,
                processed_seq=CASE WHEN ?7=1 THEN CAST(?5 AS INTEGER) ELSE processed_seq END,
                failures={mode}
             WHERE {LEASE_MATCH}"
        ))
        .bind_refs(self.arguments().iter().chain([
            &D1Type::Text(&next),
            &D1Type::Text(&processed),
            &D1Type::Integer(i32::from(self.delete_requested)),
            &D1Type::Integer(i32::from(success)),
        ]))
    }
}

enum Assignment {
    Managed(Hostname),
    Occupied,
    Deleted,
}

fn should_refresh(job: &Job, now: i64, active: bool) -> bool {
    !active
        && job.refresh_seq > job.processed_seq
        && job.last_refresh_ms.is_none_or(|last| now - last >= REFRESH_COOLDOWN)
}

fn now() -> i64 {
    Date::now().as_millis() as i64
}
