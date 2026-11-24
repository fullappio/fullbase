//! Abandoned database work: transactions whose TTL elapsed without a commit or
//! rollback.
//!
//! `transactions::operations::prune_expired` only removes the operation-batch
//! rows it owns. A transaction created by `POST /transactions` (or one left
//! `failed` by a rejected commit) stays behind after its TTL, with its staged
//! operations, baselines, upserts and numeric journals. Deleting the parent row
//! cascades all of them, which is why this sweep only deletes the transaction.
//!
//! A one-minute grace past `expires_at_ms` keeps a commit that started at the
//! boundary from racing the sweep; the commit path already rejects an expired
//! transaction, so a row deleted after the grace can never be committed.
//!
//! Import fragments (`platform_record_import_parts`) have no age column and no
//! runtime producer in this Worker: they are written by the migration importer
//! and removed by the collection/database foreign-key cascade. There is nothing
//! to expire here, so no sweep is invented for them. Uploaded source fragments
//! are released by `deletes::deployments` and `deletes::canceled_uploads`.

use worker::{Env, Result, d1::D1Type};

use super::observed;

const GRACE_MS: i32 = 60_000;
const BATCH: i32 = 500;

pub(crate) async fn transactions(env: &Env) -> Result<usize> {
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_transactions WHERE rowid IN (
                   SELECT rowid FROM platform_transactions
                   WHERE expires_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)-?1
                   ORDER BY expires_at_ms LIMIT ?2)"#,
        )
        .bind_refs([&D1Type::Integer(GRACE_MS), &D1Type::Integer(BATCH)])?
        .run()
        .await?;
    observed(&result)
}
