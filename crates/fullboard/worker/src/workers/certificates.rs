//! Certificate and custom-hostname housekeeping for the no-network profile.
//!
//! This deployment never talks to an ACME or Cloudflare API from a scheduled
//! task. `project::proxy::scheduled` already reconciles custom hostnames when an
//! edge is configured; when `APP_PROXY_ZONE_ID`/`APP_PROXY_FIXTURE_ORIGIN` is
//! absent that task returns immediately. Nothing here can issue, renew or
//! delete a remote certificate, and no state is set to a value the edge did not
//! report: the only certificate change derives from the certificate's own
//! `expireAt`, which the edge wrote.
//!
//! The sweep:
//!
//! - marks a rule whose stored `expireAt` has passed as `expiring` (a real
//!   expiry, not a guess) so the Console stops presenting it as issued;
//! - clears a lease left behind by a crashed reconciliation, which the claim
//!   query would otherwise have to wait out;
//! - removes a hostname row whose rule is gone and which never reached the
//!   edge (`provider_id` and `create_started_ms` both empty), releasing the
//!   domain; a row that may exist remotely is kept for the edge reconcile;
//! - reports, in the worker log, how many remote deletions are still waiting
//!   for an edge so an operator can see the backlog without a network call.
//!
//! Renewal itself stays with `project::proxy` when an edge exists. Without one,
//! the rule is reported as expiring and no replacement certificate is invented.

use worker::{Date, Env, Result, d1::D1Type};

use super::observed;

const BATCH: i32 = 100;

pub(crate) async fn maintain(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let expiry = db
        .prepare(
            r#"UPDATE platform_proxy_rules
               SET document=json_set(document,'$.certificateStatus','expiring')
               WHERE rowid IN (
                   SELECT rowid FROM platform_proxy_rules
                   WHERE coalesce(json_extract(document,'$.expireAt'),'')<>''
                     AND coalesce(json_extract(document,'$.certificateStatus'),'')<>'expiring'
                     AND julianday(json_extract(document,'$.expireAt'))<=julianday('now')
                   ORDER BY rowid LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(BATCH)])?
        .run()
        .await?;
    let leases = db
        .prepare(
            r#"UPDATE platform_proxy_hostnames SET lease_id=NULL,lease_until_ms=0
               WHERE rowid IN (
                   SELECT rowid FROM platform_proxy_hostnames
                   WHERE lease_id IS NOT NULL AND lease_until_ms<=?1
                   ORDER BY lease_until_ms LIMIT ?2)"#,
        )
        .bind_refs([&D1Type::Real(now as f64), &D1Type::Integer(BATCH)])?
        .run()
        .await?;
    let orphans = db
        .prepare(
            r#"DELETE FROM platform_proxy_hostnames WHERE rowid IN (
                   SELECT h.rowid FROM platform_proxy_hostnames h
                   WHERE h.provider_id IS NULL AND h.create_started_ms IS NULL
                     AND NOT EXISTS (
                         SELECT 1 FROM platform_proxy_rules r
                         WHERE (r.project_id,r.id,r.domain)=(h.project_id,h.rule_id,h.domain))
                   ORDER BY h.domain LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(BATCH)])?
        .run()
        .await?;
    let pending = db
        .prepare(
            r#"SELECT count(*) AS total FROM platform_proxy_hostnames
               WHERE delete_requested=1 AND provider_id IS NOT NULL"#,
        )
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0);
    if pending > 0 {
        worker::console_log!(
            "Certificates: {pending} custom hostname deletion(s) wait for an edge; no network call is made here",
        );
    }
    Ok(observed(&expiry)? + observed(&leases)? + observed(&orphans)?)
}
