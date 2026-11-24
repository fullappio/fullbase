//! Local operational commands that replace the local subset of `bin/*`.
//!
//! The reference ships a PHP CLI entry point per operational task. On the
//! Cloudflare target most of those processes disappear: D1 holds the queues and
//! ledgers, Cron triggers run the scheduler, and R2 replaces local storage. The
//! commands here are the operator surface that still makes sense against a local
//! D1 database, driven through the same local Wrangler the other import tools
//! use.
//!
//! | `bin/` entry point | Local status |
//! | --- | --- |
//! | `doctor` | `doctor`: config, binding, D1 and secret-presence checks |
//! | `encryption` | Cloudflare secret provisioning (`wrangler secret put`); no local database step |
//! | `install` | Cloudflare provisioning, `wrangler d1 migrations apply`; not a database command |
//! | `interval` | Cron trigger configuration; the scheduler owns intervals |
//! | `maintenance` | `maintenance`: bounded expiry and retention cleanup |
//! | `migrate` | `wrangler d1 migrations apply` plus the `*-sql` import modes |
//! | `monorepo` | Repository tooling; unchanged |
//! | `mqtt` | `MqttBroker` Durable Object; worker runtime |
//! | `queue-count-failed` | `queue-count-failed`: failed ledger rows |
//! | `queue-count-processing` | `queue-count-processing`: claimed/in-flight rows |
//! | `queue-count-success` | `queue-count-success`: settled rows |
//! | `queue-retry` | `queue-retry`: requeue failed webhook and VCS rows |
//! | `realtime` | `Realtime` Durable Object; worker runtime |
//! | `release` | Repository release tooling; unchanged |
//! | `schedule` and `schedule-*` | Cloudflare Cron triggers plus `platform_worker_jobs`; the scheduler owns them |
//! | `screenshot` | Browser-rendering compute provisioning; no local D1 command |
//! | `sdks`, `specs` | Repository generation tooling; unchanged |
//! | `ssl` | Cloudflare custom hostname/TLS provisioning; not a local database command |
//! | `stats-resources` | `stats-resources`: resource gauges from D1 rows |
//! | `task-time-travel` | Repository historical tooling; unchanged |
//! | `test` | Repository test tooling; unchanged |
//! | `upgrade` | Cloudflare provisioning and D1 migrations; not a local database command |
//! | `usage-setup` | `usage-setup`: verifies the local usage tables and summarizes them |
//! | `vars` | `vars`: variable and binding names with set/unset state, never values |
//! | `worker` and `worker-*` | Cloudflare Worker queues, Cron and the `events.rs` task matrix |
//! | `worker-screenshots`, `worker-videos` | Compute/browser provisioning; no local D1 command |
//! | `worker-stats-resources` | `stats-resources` |
//! | `worker-stats-usage` | The usage pipeline writing `platform_usage_events`/`platform_usage_gauges` |
//! | `worker-migrations` | `wrangler d1 migrations apply` |
//!
//! Every command takes the local Wrangler triple
//! `<wrangler-binary> <wrangler-config> <local-state-dir>` first, matching the
//! `site-assets-local`, `worker-bundle-local` and `compute-archive-local`
//! modes. Commands are read-only unless they say otherwise, bound every write
//! with a limit (or a fixed batch), tolerate a database whose migrations have
//! not run yet where a count can safely report zero, and exit non-zero on a
//! failed statement.
//!
//! Limits: `queue-count-*` reports durable ledger rows, not transient broker
//! depth; the outbox has no failure or claim marker, so `events` only appears in
//! the success counts and the scheduler retries pending events. `queue-retry`
//! requeues webhook and VCS ledger rows only, and does not re-enable a webhook
//! disabled by its own failure threshold. `maintenance` deletes D1 rows only:
//! the Worker's R2 garbage collector still removes the objects, and the
//! `r2GcPending` counts tell an operator how much cleanup is waiting. The
//! `stats-resources` page is resumable with `--after <project-id>`; it writes
//! gauges for one bounded project page per run. `usage-setup` verifies the
//! local usage tables; the D1 migrations own their schema and this command never
//! creates or alters tables.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{Result, projects::literal, write_record};

const DATABASE: &str = "fullboard-platform-local";
const DEFAULT_BATCH: i64 = 500;
const MAX_BATCH: i64 = 5_000;
const DEFAULT_RETENTION_DAYS: i64 = 7;
const MAX_RETENTION_DAYS: i64 = 3_650;
const DEFAULT_PROJECTS: i64 = 20;
const MAX_PROJECTS: i64 = 500;
const DEFAULT_RETRY: i64 = 100;
const MAX_RETRY: i64 = 1_000;
const GAUGE_STATEMENTS: usize = 100;
const DAY_MS: i64 = 86_400_000;

const REQUIRED_BINDINGS: &[(&str, &str)] = &[
    ("PLATFORM", "d1"),
    ("FILES", "r2"),
    ("FUNCTIONS", "r2"),
    ("SITES", "r2"),
    ("BUILDS", "r2"),
    ("EVENTS", "queue"),
    ("REALTIME", "durable-object"),
    ("MQTT", "durable-object"),
];

const REQUIRED_TABLES: &[&str] = &[
    "platform_projects",
    "platform_users",
    "platform_sessions",
    "platform_outbox",
    "platform_event_log",
    "platform_storage_files",
    "platform_worker_jobs",
    "platform_usage_events",
    "platform_usage_gauges",
];

/// Name, secret, required. Values are never printed by `vars` or `doctor`.
const VARIABLES: &[(&str, bool, bool)] = &[
    ("APP_ENV", false, false),
    ("_APP_ENV", false, false),
    ("APP_LOCALE", false, true),
    ("APP_STORAGE_ANTIVIRUS", false, false),
    ("APP_STORAGE_SIGNATURE", false, false),
    ("_APP_OPENSSL_KEY_V1", true, false),
    ("_APP_OPENSSL_KEY_CURRENT", false, false),
    ("_APP_OPENSSL_KEY_OLDEST", false, false),
    ("_APP_USAGE_STATS", false, false),
    ("_APP_OPTIONS_ABUSE", false, false),
    ("_APP_DOMAIN", false, false),
    ("_APP_CONSOLE_URL", false, false),
    ("_APP_STORAGE_UPLOAD_RETENTION", false, false),
    ("_APP_MAINTENANCE_RETENTION_EVENTS", false, false),
    ("_APP_MAINTENANCE_RETENTION_DELIVERIES", false, false),
    ("_APP_WEBHOOK_MAX_FAILED_ATTEMPTS", false, false),
    ("AUTH_EMAIL_FROM", false, false),
];

const INSECURE_KEY: &str = "your-secret-key";

pub fn handles(mode: &str) -> bool {
    matches!(
        mode,
        "queue-count-failed"
            | "queue-count-processing"
            | "queue-count-success"
            | "queue-retry"
            | "maintenance"
            | "stats-resources"
            | "usage-setup"
            | "vars"
            | "doctor"
    )
}

pub fn run(args: &[String]) -> Result<()> {
    let Some(mode) = args.first() else {
        return Err("missing operational command".into());
    };
    let rest = &args[1..];
    match mode.as_str() {
        "queue-count-failed" => queue_count(rest, "failed"),
        "queue-count-processing" => queue_count(rest, "processing"),
        "queue-count-success" => queue_count(rest, "success"),
        "queue-retry" => queue_retry(rest),
        "maintenance" => maintenance(rest),
        "stats-resources" => stats_resources(rest),
        "usage-setup" => usage_setup(rest),
        "vars" => vars(rest),
        "doctor" => doctor(rest),
        other => Err(format!("unknown operational command: {other}").into()),
    }
}

struct Engine {
    binary: String,
    config: PathBuf,
    state: PathBuf,
}

impl Engine {
    fn new(binary: &str, config: &str, state: &str) -> Result<Self> {
        let config = fs::canonicalize(config)
            .map_err(|_| "the Wrangler config is not readable; pass the path to wrangler.toml")?;
        fs::create_dir_all(state)?;
        let state = fs::canonicalize(state)?;
        Ok(Self { binary: binary.to_owned(), config, state })
    }

    fn version(&self) -> Result<String> {
        let output = Command::new(&self.binary)
            .arg("--version")
            .env("CI", "1")
            .env("WRANGLER_SEND_METRICS", "false")
            .env("NO_COLOR", "1")
            .output()
            .map_err(|_| "cannot execute the local Wrangler binary")?;
        if !output.status.success() {
            return Err("the local Wrangler binary did not report a version".into());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stdout.lines().chain(stderr.lines()).find(|line| !line.trim().is_empty()).unwrap_or("");
        Ok(line.trim().to_owned())
    }

    /// Run one SQL script and return every result row of every statement. Using
    /// a file keeps long aggregation batches off the command line.
    fn run(&self, sql: &str) -> Result<Vec<Value>> {
        let mut file = tempfile::Builder::new().prefix("fullboard-ops-").suffix(".sql").tempfile()?;
        file.write_all(sql.trim_end().as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        let output = Command::new(&self.binary)
            .args(["d1", "execute", DATABASE, "--config"])
            .arg(&self.config)
            .args(["--local", "--persist-to"])
            .arg(&self.state)
            .args(["--json", "--file"])
            .arg(file.path())
            .env("CI", "1")
            .env("WRANGLER_SEND_METRICS", "false")
            .env("NO_COLOR", "1")
            .output()
            .map_err(|_| "cannot execute the local Wrangler binary")?;
        if !output.status.success() {
            return Err(format!("local D1 command failed: {}", failure(&output)).into());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let entries = parse_entries(&stdout)?;
        let mut rows = Vec::new();
        for entry in entries {
            if let Some(results) = entry.get("results").and_then(Value::as_array) {
                rows.extend(results.iter().cloned());
            }
        }
        Ok(rows)
    }

    fn tables(&self) -> Result<BTreeSet<String>> {
        let rows = self.run("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
        Ok(rows.iter().filter_map(|row| row.get("name").and_then(Value::as_str).map(str::to_owned)).collect())
    }
}

fn failure(output: &std::process::Output) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout)
        && let Some(text) = value.pointer("/error/text").and_then(Value::as_str)
    {
        return truncate(text, 400);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return truncate(stderr, 400);
    }
    format!("exit status {}", output.status)
}

fn parse_entries(stdout: &str) -> Result<Vec<Value>> {
    if let Ok(entries) = serde_json::from_str::<Vec<Value>>(stdout) {
        return Ok(entries);
    }
    if let (Some(start), Some(end)) = (stdout.find('['), stdout.rfind(']'))
        && start < end
        && let Ok(entries) = serde_json::from_str::<Vec<Value>>(&stdout[start..=end])
    {
        return Ok(entries);
    }
    Err("local Wrangler did not return JSON results".into())
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit { value.to_owned() } else { value.chars().take(limit).collect() }
}

fn now_ms() -> Result<i64> {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    i64::try_from(millis).map_err(|_| "the system clock is outside the supported range".into())
}

fn iso_ms(millis: i64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(|| "the retention cutoff is outside the supported range".into())
}

fn location<'a>(args: &'a [String], command: &str) -> Result<(&'a str, &'a str, &'a str, &'a [String])> {
    let [binary, config, state, rest @ ..] = args else {
        return Err(format!(
            "usage: fullboard-migration {command} <wrangler-binary> <wrangler-config> <local-state-dir>"
        )
        .into());
    };
    Ok((binary, config, state, rest))
}

fn flags(rest: &[String], allowed: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    let mut index = 0;
    while index < rest.len() {
        let argument = &rest[index];
        let Some(name) = argument.strip_prefix("--") else {
            return Err(format!("unexpected argument: {argument}").into());
        };
        let (name, inline) = match name.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (name, None),
        };
        if !allowed.contains(&name) {
            return Err(format!("unknown option: --{name}").into());
        }
        let value = match inline {
            Some(value) => value,
            None => {
                index += 1;
                rest.get(index).cloned().ok_or_else(|| format!("--{name} needs a value"))?
            }
        };
        if values.insert(name.to_owned(), value).is_some() {
            return Err(format!("--{name} is repeated").into());
        }
        index += 1;
    }
    Ok(values)
}

fn number(values: &BTreeMap<String, String>, name: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    let Some(value) = values.get(name) else {
        return Ok(default);
    };
    let parsed: i64 = value.parse().map_err(|_| format!("--{name} must be a whole number"))?;
    if !(min..=max).contains(&parsed) {
        return Err(format!("--{name} must be between {min} and {max}").into());
    }
    Ok(parsed)
}

fn count(row: &Value, field: &str) -> i64 {
    row.get(field).and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|value| value as i64))).unwrap_or(0)
}

struct CountSource {
    queue: &'static str,
    table: &'static str,
    predicate: &'static str,
}

fn count_sources(status: &str) -> Vec<CountSource> {
    match status {
        "failed" => vec![
            CountSource { queue: "webhooks", table: "platform_webhook_deliveries", predicate: "status='failed'" },
            CountSource { queue: "vcs", table: "platform_vcs_jobs", predicate: "status='failed'" },
            CountSource {
                queue: "functions",
                table: "platform_function_executions",
                predicate: "json_extract(response,'$.status')='failed'",
            },
            CountSource { queue: "messaging", table: "platform_messaging_messages", predicate: "status='failed'" },
        ],
        "processing" => vec![
            CountSource { queue: "webhooks", table: "platform_webhook_deliveries", predicate: "status='sending'" },
            CountSource { queue: "vcs", table: "platform_vcs_jobs", predicate: "status='processing'" },
            CountSource { queue: "functions", table: "platform_function_jobs", predicate: "started_at_ms IS NOT NULL" },
            CountSource { queue: "messaging", table: "platform_messaging_messages", predicate: "status='processing'" },
        ],
        _ => vec![
            CountSource { queue: "events", table: "platform_outbox", predicate: "dispatched_at IS NOT NULL" },
            CountSource {
                queue: "webhooks",
                table: "platform_webhook_deliveries",
                predicate: "status IN ('delivered','skipped')",
            },
            CountSource { queue: "vcs", table: "platform_vcs_jobs", predicate: "status='done'" },
            CountSource {
                queue: "functions",
                table: "platform_function_executions",
                predicate: "json_extract(response,'$.status')='completed'",
            },
            CountSource { queue: "messaging", table: "platform_messaging_messages", predicate: "status='sent'" },
        ],
    }
}

fn queue_count(args: &[String], status: &str) -> Result<()> {
    let command = format!("queue-count-{status}");
    let (binary, config, state, rest) = location(args, &command)?;
    if !rest.is_empty() {
        return Err(format!(
            "usage: fullboard-migration {command} <wrangler-binary> <wrangler-config> <local-state-dir>"
        )
        .into());
    }
    let engine = Engine::new(binary, config, state)?;
    let tables = engine.tables()?;
    let sources = count_sources(status);
    let mut missing = BTreeSet::new();
    let mut observed = Vec::new();
    for source in &sources {
        if tables.contains(source.table) {
            observed.push(source);
        } else {
            missing.insert(source.table.to_owned());
        }
    }
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    if !observed.is_empty() {
        let query = observed
            .iter()
            .map(|source| {
                format!(
                    "SELECT {} AS queue, COUNT(*) AS count FROM {} WHERE {}",
                    literal(source.queue),
                    source.table,
                    source.predicate
                )
            })
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        for row in engine.run(&query)? {
            if let Some(queue) = row.get("queue").and_then(Value::as_str) {
                counts.insert(
                    match queue {
                        "events" => "events",
                        "webhooks" => "webhooks",
                        "vcs" => "vcs",
                        "functions" => "functions",
                        "messaging" => "messaging",
                        _ => continue,
                    },
                    count(&row, "count"),
                );
            }
        }
    }
    let queues: Vec<Value> = ["events", "webhooks", "vcs", "functions", "messaging"]
        .into_iter()
        .map(|queue| json!({"name": queue, "count": counts.get(queue).copied().unwrap_or(0)}))
        .collect();
    let total = queues.iter().map(|queue| queue["count"].as_i64().unwrap_or(0)).sum::<i64>();
    let missing: Vec<_> = missing.into_iter().collect();
    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": command,
            "status": status,
            "total": total,
            "queues": queues,
            "missingTables": missing,
        }),
    )
}

struct RetryTarget {
    name: &'static str,
    table: &'static str,
    sql: String,
    remaining: &'static str,
}

fn retry_targets(name: &str, now: i64, limit: i64) -> Result<Vec<RetryTarget>> {
    let mut targets = Vec::new();
    if matches!(name, "webhooks" | "v1-webhooks") {
        targets.push(RetryTarget {
            name: "webhooks",
            table: "platform_webhook_deliveries",
            sql: format!(
                "UPDATE platform_webhook_deliveries
                 SET status='pending',attempts=0,response_status=NULL,error='',next_attempt_at_ms={now}
                 WHERE id IN (
                     SELECT id FROM platform_webhook_deliveries
                     WHERE status='failed' ORDER BY id LIMIT {limit})
                 RETURNING id"
            ),
            remaining: "SELECT COUNT(*) AS count FROM platform_webhook_deliveries WHERE status='failed'",
        });
    } else if matches!(name, "vcs" | "v1-vcs") {
        let stamp = iso_ms(now)?;
        let stamp = literal(&stamp);
        targets.push(RetryTarget {
            name: "vcs",
            table: "platform_vcs_jobs",
            sql: format!(
                "UPDATE platform_vcs_jobs
                 SET status='pending',attempts=0,available_at_ms={now},updated_at={stamp}
                 WHERE rowid IN (
                     SELECT rowid FROM platform_vcs_jobs
                     WHERE status='failed' ORDER BY created_at,id LIMIT {limit})
                 RETURNING 1"
            ),
            remaining: "SELECT COUNT(*) AS count FROM platform_vcs_jobs WHERE status='failed'",
        });
    } else if name != "all" {
        return Err(format!(
            "queue {name} is not retryable: use webhooks, vcs or all. Event rows retry from the outbox scheduler, \
             and messaging retries would send duplicate mail."
        )
        .into());
    }
    if targets.is_empty() {
        targets = retry_targets("webhooks", now, limit)?;
        targets.extend(retry_targets("vcs", now, limit)?);
    }
    Ok(targets)
}

fn queue_retry(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "queue-retry")?;
    let Some((queue, options)) = rest.split_first() else {
        return Err(
            "usage: fullboard-migration queue-retry <wrangler-binary> <wrangler-config> <local-state-dir> <queue|all> [--limit N]"
                .into(),
        );
    };
    let values = flags(options, &["limit"])?;
    let limit = number(&values, "limit", DEFAULT_RETRY, 1, MAX_RETRY)?;
    let engine = Engine::new(binary, config, state)?;
    let tables = engine.tables()?;
    let now = now_ms()?;
    let targets = retry_targets(queue.as_str(), now, limit)?;
    let mut total = 0;
    let mut reports = Vec::new();
    let mut missing = Vec::new();
    for target in targets {
        if !tables.contains(target.table) {
            if queue.as_str() == "all" {
                missing.push(target.table);
                continue;
            }
            return Err(format!("queue {} is unavailable: table {} is missing", target.name, target.table).into());
        }
        let retried = engine.run(&target.sql)?.len() as i64;
        let remaining = engine.run(target.remaining)?.first().map_or(0, |row| count(row, "count"));
        total += retried;
        reports.push(json!({"queue": target.name, "retried": retried, "remaining": remaining}));
    }
    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "queue-retry",
            "queue": queue,
            "limit": limit,
            "retried": total,
            "queues": reports,
            "missingTables": missing,
        }),
    )
}

struct Step {
    name: &'static str,
    table: &'static str,
    requires: &'static [&'static str],
    sql: String,
}

fn bounded_delete(table: &str, predicate: &str, order: &str, batch: i64) -> String {
    format!(
        "DELETE FROM {table} WHERE rowid IN (
             SELECT rowid FROM {table} WHERE {predicate} ORDER BY {order} LIMIT {batch})
         RETURNING 1"
    )
}

fn maintenance(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "maintenance")?;
    let values = flags(rest, &["batch", "retention-days"])?;
    let batch = number(&values, "batch", DEFAULT_BATCH, 1, MAX_BATCH)?;
    let retention = number(&values, "retention-days", DEFAULT_RETENTION_DAYS, 1, MAX_RETENTION_DAYS)?;
    let engine = Engine::new(binary, config, state)?;
    let tables = engine.tables()?;
    let now = now_ms()?;
    let cutoff_ms = now.saturating_sub(retention.saturating_mul(DAY_MS));
    let cutoff = literal(&iso_ms(cutoff_ms)?);

    let mut steps = vec![
        Step {
            name: "sessions",
            table: "platform_sessions",
            requires: &["platform_sessions"],
            sql: bounded_delete("platform_sessions", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "refresh_nonces",
            table: "platform_session_refresh",
            requires: &["platform_session_refresh"],
            sql: bounded_delete("platform_session_refresh", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "file_tokens",
            table: "platform_file_tokens",
            requires: &["platform_file_tokens"],
            sql: bounded_delete(
                "platform_file_tokens",
                &format!("expires_at_ms IS NOT NULL AND expires_at_ms<{now}"),
                "expires_at_ms",
                batch,
            ),
        },
        Step {
            name: "email_tokens",
            table: "platform_email_tokens",
            requires: &["platform_email_tokens"],
            sql: bounded_delete("platform_email_tokens", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "account_tokens",
            table: "platform_account_tokens",
            requires: &["platform_account_tokens"],
            sql: bounded_delete("platform_account_tokens", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "mfa_challenges",
            table: "platform_mfa_challenges",
            requires: &["platform_mfa_challenges"],
            sql: bounded_delete("platform_mfa_challenges", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "passkey_challenges",
            table: "platform_passkey_challenges",
            requires: &["platform_passkey_challenges"],
            sql: bounded_delete("platform_passkey_challenges", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "passkey_tokens",
            table: "platform_passkey_tokens",
            requires: &["platform_passkey_tokens"],
            sql: bounded_delete("platform_passkey_tokens", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "oauth2_flows",
            table: "platform_oauth2_flows",
            requires: &["platform_oauth2_flows"],
            sql: bounded_delete("platform_oauth2_flows", &format!("expires_at_ms<{now}"), "expires_at_ms", batch),
        },
        Step {
            name: "storage_uploads",
            table: "platform_storage_files",
            requires: &["platform_storage_files"],
            sql: bounded_delete(
                "platform_storage_files",
                &format!("state='uploading' AND reserved_until_ms<{now}"),
                "reserved_until_ms",
                batch,
            ),
        },
        Step {
            name: "compute_uploads",
            table: "platform_compute_uploads",
            requires: &["platform_compute_uploads", "platform_compute_deployments"],
            sql: format!(
                "DELETE FROM platform_compute_uploads WHERE rowid IN (
                     SELECT u.rowid FROM platform_compute_uploads u
                     JOIN platform_compute_deployments d
                       ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
                     WHERE d.status IN ('failed','canceled','ready') AND u.received<u.parts
                     ORDER BY u.created_at_ms LIMIT {batch})
                 RETURNING 1"
            ),
        },
        Step {
            name: "webhook_deliveries",
            table: "platform_webhook_deliveries",
            requires: &["platform_webhook_deliveries"],
            sql: bounded_delete(
                "platform_webhook_deliveries",
                &format!("status IN ('delivered','failed','skipped') AND created_at_ms<CAST({} AS INTEGER)", cutoff_ms),
                "created_at_ms",
                batch,
            ),
        },
    ];

    let payloads = tables.contains("platform_function_event_payloads");
    let deletable = format!(
        "SELECT o.id FROM platform_outbox o
         WHERE o.dispatched_at IS NOT NULL AND o.dispatched_at<{cutoff}{}
         ORDER BY o.id LIMIT {batch}",
        if payloads {
            " AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)"
        } else {
            ""
        }
    );
    steps.push(Step {
        name: "event_log",
        table: "platform_event_log",
        requires: &["platform_event_log", "platform_outbox"],
        sql: format!("DELETE FROM platform_event_log WHERE outbox_id IN ({deletable}) RETURNING 1"),
    });
    steps.push(Step {
        name: "outbox",
        table: "platform_outbox",
        requires: &["platform_outbox"],
        sql: format!("DELETE FROM platform_outbox WHERE id IN ({deletable}) RETURNING 1"),
    });

    let mut deleted = BTreeMap::new();
    let mut skipped = BTreeSet::new();
    for step in steps {
        if !step.requires.iter().all(|table| tables.contains(*table)) {
            skipped.insert(step.table.to_owned());
            continue;
        }
        let changes = engine.run(&step.sql)?.len() as i64;
        deleted.insert(step.name, changes);
    }

    let mut pending = serde_json::Map::new();
    if tables.contains("platform_storage_gc") {
        let mut conditions = vec![format!("g.remove_after_ms<={now}")];
        for table in ["platform_storage_files", "platform_compute_upload_parts", "platform_compute_archive_parts"] {
            if tables.contains(table) {
                conditions.push(format!("NOT EXISTS (SELECT 1 FROM {table} r WHERE r.object_key=g.object_key)"));
            }
        }
        let rows = engine
            .run(&format!("SELECT COUNT(*) AS count FROM platform_storage_gc g WHERE {}", conditions.join(" AND ")))?;
        pending.insert("storageR2".to_owned(), json!(rows.first().map_or(0, |row| count(row, "count"))));
    }
    if tables.contains("platform_storage_upload_gc") {
        let rows = engine.run("SELECT COUNT(*) AS count FROM platform_storage_upload_gc")?;
        pending.insert("uploadR2".to_owned(), json!(rows.first().map_or(0, |row| count(row, "count"))));
    }

    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "maintenance",
            "batch": batch,
            "retentionDays": retention,
            "deleted": deleted,
            "skippedTables": skipped.into_iter().collect::<Vec<_>>(),
            "r2GcPending": pending,
        }),
    )
}

struct Metric {
    name: &'static str,
    requires: &'static str,
    expression: String,
}

fn resource_metrics(now: i64) -> Vec<Metric> {
    vec![
        Metric {
            name: "users",
            requires: "platform_users",
            expression: "(SELECT COUNT(*) FROM platform_users r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "teams",
            requires: "platform_teams",
            expression: "(SELECT COUNT(*) FROM platform_teams r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "sessions",
            requires: "platform_sessions",
            expression: format!(
                "(SELECT COUNT(*) FROM platform_sessions r WHERE r.project_id=p.id AND r.expires_at_ms>{now})"
            ),
        },
        Metric {
            name: "databases",
            requires: "platform_database_catalog",
            expression: "(SELECT COUNT(*) FROM platform_database_catalog r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "collections",
            requires: "platform_collection_catalog",
            expression: "(SELECT COUNT(*) FROM platform_collection_catalog r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "documents",
            requires: "platform_data_records",
            expression: "(SELECT COUNT(*) FROM platform_data_records r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "buckets",
            requires: "platform_storage_buckets",
            expression: "(SELECT COUNT(*) FROM platform_storage_buckets r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "files",
            requires: "platform_storage_files",
            expression: "(SELECT COUNT(*) FROM platform_storage_files r WHERE r.project_id=p.id AND r.state='ready')"
                .to_owned(),
        },
        Metric {
            name: "storage",
            requires: "platform_storage_files",
            expression: "(SELECT COALESCE(SUM(CAST(json_extract(r.response,'$.sizeActual') AS INTEGER)),0)
                          FROM platform_storage_files r WHERE r.project_id=p.id AND r.state='ready')"
                .to_owned(),
        },
        Metric {
            name: "functions",
            requires: "platform_compute_resources",
            expression: "(SELECT COUNT(*) FROM platform_compute_resources r
                          WHERE r.project_id=p.id AND r.kind='function')"
                .to_owned(),
        },
        Metric {
            name: "sites",
            requires: "platform_compute_resources",
            expression: "(SELECT COUNT(*) FROM platform_compute_resources r
                          WHERE r.project_id=p.id AND r.kind='site')"
                .to_owned(),
        },
        Metric {
            name: "deployments",
            requires: "platform_compute_deployments",
            expression: "(SELECT COUNT(*) FROM platform_compute_deployments r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "messages",
            requires: "platform_messaging_messages",
            expression: "(SELECT COUNT(*) FROM platform_messaging_messages r WHERE r.project_id=p.id)".to_owned(),
        },
        Metric {
            name: "topics",
            requires: "platform_messaging_topics",
            expression: "(SELECT COUNT(*) FROM platform_messaging_topics r WHERE r.project_id=p.id)".to_owned(),
        },
    ]
}

fn stats_resources(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "stats-resources")?;
    let values = flags(rest, &["limit", "after"])?;
    let limit = number(&values, "limit", DEFAULT_PROJECTS, 1, MAX_PROJECTS)?;
    let after = values.get("after").cloned().unwrap_or_default();
    let engine = Engine::new(binary, config, state)?;
    let tables = engine.tables()?;
    let now = now_ms()?;
    let metrics = resource_metrics(now);
    let missing: BTreeSet<_> = metrics
        .iter()
        .filter(|metric| !tables.contains(metric.requires))
        .map(|metric| metric.requires.to_owned())
        .collect();

    let mut projects = Vec::new();
    if tables.contains("platform_projects") {
        let rows = engine
            .run(&format!("SELECT id FROM platform_projects WHERE id>{} ORDER BY id LIMIT {limit}", literal(&after)))?;
        projects = rows.iter().filter_map(|row| row.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
    }
    let next =
        if projects.len() < limit as usize { String::new() } else { projects.last().cloned().unwrap_or_default() };
    if projects.is_empty() {
        write_record(
            &mut io::stdout().lock(),
            &json!({
                "command": "stats-resources",
                "projects": 0,
                "gaugesWritten": 0,
                "resources": [],
                "next": next,
                "missingTables": missing.into_iter().collect::<Vec<_>>(),
            }),
        )?;
        return Ok(());
    }

    let expressions = metrics
        .iter()
        .map(|metric| {
            if tables.contains(metric.requires) {
                format!("{} AS {}", metric.expression, metric.name)
            } else {
                format!("0 AS {}", metric.name)
            }
        })
        .collect::<Vec<_>>()
        .join(",\n  ");
    let page = projects.iter().map(|project| literal(project)).collect::<Vec<_>>().join(",");
    let query = format!(
        "SELECT p.id AS project,\n  {expressions}\nFROM platform_projects p\nWHERE p.id IN ({page})\nORDER BY p.id"
    );
    let rows = engine.run(&query)?;

    let mut gauges = Vec::new();
    let mut resources = Vec::new();
    let mut gauge_written = 0;
    if tables.contains("platform_usage_gauges") {
        for row in &rows {
            let Some(project) = row.get("project").and_then(Value::as_str) else {
                continue;
            };
            let project_literal = literal(project);
            let mut resource = serde_json::Map::new();
            resource.insert("project".to_owned(), json!(project));
            for metric in &metrics {
                let value = count(row, metric.name);
                resource.insert(metric.name.to_owned(), json!(value));
                gauges.push(format!(
                    "INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
                     SELECT {project_literal},{},{now},{value},'{{}}'
                     WHERE NOT EXISTS (
                         SELECT 1 FROM platform_usage_gauges g
                         WHERE g.project_id={project_literal} AND g.metric={}
                           AND g.value={value}
                           AND g.sequence=(SELECT MAX(sequence) FROM platform_usage_gauges
                                           WHERE project_id={project_literal} AND metric={}))
                     RETURNING sequence",
                    literal(metric.name),
                    literal(metric.name),
                    literal(metric.name),
                ));
            }
            resources.push(Value::Object(resource));
        }
        for chunk in gauges.chunks(GAUGE_STATEMENTS) {
            gauge_written += engine.run(&chunk.join(";\n"))?.len() as i64;
        }
    }

    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "stats-resources",
            "projects": rows.len(),
            "gaugesWritten": gauge_written,
            "resources": resources,
            "next": next,
            "missingTables": missing.into_iter().collect::<Vec<_>>(),
        }),
    )
}

fn usage_setup(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "usage-setup")?;
    if !rest.is_empty() {
        return Err(
            "usage: fullboard-migration usage-setup <wrangler-binary> <wrangler-config> <local-state-dir>".into()
        );
    }
    let engine = Engine::new(binary, config, state)?;
    let tables = engine.tables()?;
    let missing: Vec<_> = ["platform_usage_events", "platform_usage_gauges"]
        .into_iter()
        .filter(|table| !tables.contains(*table))
        .collect();
    let events = if tables.contains("platform_usage_events") {
        engine.run(
            "SELECT metric,COUNT(*) AS rows,COALESCE(SUM(value),0) AS total,MAX(time_ms) AS last_ms
             FROM platform_usage_events GROUP BY metric ORDER BY metric",
        )?
    } else {
        Vec::new()
    };
    let gauges = if tables.contains("platform_usage_gauges") {
        engine.run(
            "SELECT metric,COUNT(*) AS rows,COUNT(DISTINCT project_id) AS projects,MAX(time_ms) AS last_ms
             FROM platform_usage_gauges GROUP BY metric ORDER BY metric",
        )?
    } else {
        Vec::new()
    };
    let ready = missing.is_empty();
    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "usage-setup",
            "ready": ready,
            "missingTables": missing,
            "events": events,
            "gauges": gauges,
        }),
    )?;
    if !ready {
        return Err("local usage tables are missing; apply the D1 migrations before using the usage routes".into());
    }
    Ok(())
}

#[derive(Default)]
struct WranglerConfig {
    bindings: BTreeMap<String, String>,
    vars: BTreeMap<String, String>,
}

fn parse_config(path: &Path) -> Result<WranglerConfig> {
    let text = fs::read_to_string(path).map_err(|_| "the Wrangler config is not readable")?;
    let mut config = WranglerConfig::default();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix("[[").and_then(|line| line.strip_suffix("]]")) {
            section = name.trim().to_owned();
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            section = name.trim().to_owned();
            continue;
        }
        if section == "vars" {
            if let Some((name, value)) = line.split_once('=') {
                config.vars.insert(name.trim().to_owned(), unquote(value.trim()).to_owned());
            }
            continue;
        }
        let Some(kind) = binding_kind(&section) else {
            continue;
        };
        if let Some((name, value)) = line.split_once('=')
            && (name.trim() == "binding" || (kind == "durable-object" && name.trim() == "name"))
            && let Some(binding) = value.trim().strip_prefix('"').and_then(|value| value.split('"').next())
        {
            config.bindings.insert(binding.to_owned(), kind.to_owned());
        }
    }
    Ok(config)
}

fn binding_kind(section: &str) -> Option<&'static str> {
    match section {
        "d1_databases" => Some("d1"),
        "r2_buckets" => Some("r2"),
        "queues.producers" => Some("queue"),
        "queues.consumers" => Some("queue-consumer"),
        "durable_objects.bindings" => Some("durable-object"),
        "worker_loaders" => Some("worker-loader"),
        _ => None,
    }
}

fn unquote(value: &str) -> &str {
    let Some(value) = value.strip_prefix('"') else {
        return value;
    };
    value.split('"').next().unwrap_or(value)
}

fn parse_dev_vars(config: &Path) -> BTreeMap<String, String> {
    let path = config.parent().unwrap_or_else(|| Path::new(".")).join(".dev.vars");
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = line.split_once('=') {
            values.insert(name.trim().to_owned(), value.trim().to_owned());
        }
    }
    values
}

fn resolved_vars(config: &WranglerConfig, dev: &BTreeMap<String, String>) -> BTreeMap<String, (String, &'static str)> {
    let mut resolved = BTreeMap::new();
    for (name, value) in &config.vars {
        resolved.insert(name.clone(), (value.clone(), "config"));
    }
    for (name, value) in dev {
        resolved.insert(name.clone(), (value.clone(), "dev.vars"));
    }
    for name in VARIABLES.iter().map(|(name, _, _)| *name) {
        if let Ok(value) = std::env::var(name) {
            resolved.insert(name.to_owned(), (value, "environment"));
        }
    }
    resolved
}

fn vars(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "vars")?;
    if !rest.is_empty() {
        return Err("usage: fullboard-migration vars <wrangler-binary> <wrangler-config> <local-state-dir>".into());
    }
    let engine = Engine::new(binary, config, state)?;
    let config = parse_config(&engine.config)?;
    let dev = parse_dev_vars(&engine.config);
    let resolved = resolved_vars(&config, &dev);
    let mut variables = Vec::new();
    let mut known = BTreeSet::new();
    for (name, secret, required) in VARIABLES {
        known.insert(*name);
        let (status, source) = match resolved.get(*name) {
            Some((_, source)) => ("set", *source),
            None => ("unset", "none"),
        };
        variables.push(json!({
            "name": name,
            "secret": secret,
            "required": required,
            "status": status,
            "source": source,
        }));
    }
    for (name, _) in &config.vars {
        if !known.contains(name.as_str()) {
            variables.push(json!({
                "name": name,
                "secret": false,
                "required": false,
                "status": "set",
                "source": "config",
            }));
        }
    }
    let bindings: Vec<_> =
        config.bindings.iter().map(|(name, kind)| json!({"name": name, "kind": kind, "status": "set"})).collect();
    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "vars",
            "config": engine.config.to_string_lossy(),
            "bindings": bindings,
            "variables": variables,
        }),
    )
}

fn doctor(args: &[String]) -> Result<()> {
    let (binary, config, state, rest) = location(args, "doctor")?;
    if !rest.is_empty() {
        return Err("usage: fullboard-migration doctor <wrangler-binary> <wrangler-config> <local-state-dir>".into());
    }
    let engine = Engine::new(binary, config, state)?;
    let mut checks = Vec::new();
    match engine.version() {
        Ok(version) => checks.push(json!({"name": "wrangler", "status": "pass", "detail": version})),
        Err(error) => checks.push(json!({"name": "wrangler", "status": "fail", "detail": error.to_string()})),
    }

    let parsed = parse_config(&engine.config);
    let default_config = WranglerConfig::default();
    let (config, config_detail) = match &parsed {
        Ok(config) => {
            (config, format!("{} bindings, {} configured variables", config.bindings.len(), config.vars.len()))
        }
        Err(error) => (&default_config, error.to_string()),
    };
    checks.push(json!({
        "name": "config",
        "status": if parsed.is_ok() { "pass" } else { "fail" },
        "detail": config_detail,
    }));

    let missing_bindings: Vec<_> = REQUIRED_BINDINGS
        .iter()
        .filter(|(name, kind)| config.bindings.get(*name).is_none_or(|actual| actual.as_str() != *kind))
        .map(|(name, _)| *name)
        .collect();
    checks.push(json!({
        "name": "bindings",
        "status": if missing_bindings.is_empty() { "pass" } else { "fail" },
        "detail": if missing_bindings.is_empty() {
            "all required bindings are present".to_owned()
        } else {
            format!("missing or mismatched: {}", missing_bindings.join(", "))
        },
    }));

    let tables = engine.tables();
    let tables = match tables {
        Ok(tables) => {
            checks.push(json!({
                "name": "database",
                "status": "pass",
                "detail": format!("{} tables reachable", tables.len()),
            }));
            tables
        }
        Err(error) => {
            checks.push(json!({"name": "database", "status": "fail", "detail": error.to_string()}));
            BTreeSet::new()
        }
    };
    let missing_tables: Vec<_> = REQUIRED_TABLES.iter().filter(|table| !tables.contains(**table)).copied().collect();
    checks.push(json!({
        "name": "schema",
        "status": if missing_tables.is_empty() { "pass" } else { "fail" },
        "detail": if missing_tables.is_empty() {
            "required tables are present".to_owned()
        } else {
            format!("missing: {}; apply the D1 migrations", missing_tables.join(", "))
        },
    }));
    if missing_tables.is_empty() {
        let count_query = "SELECT
            (SELECT COUNT(*) FROM platform_projects) AS projects,
            (SELECT COUNT(*) FROM platform_outbox WHERE dispatched_at IS NULL) AS pendingEvents";
        match engine.run(&count_query) {
            Ok(rows) => {
                let row = rows.first().cloned().unwrap_or_else(|| json!({}));
                checks.push(json!({
                    "name": "readiness",
                    "status": "pass",
                    "detail": format!(
                        "{} projects, {} pending events",
                        count(&row, "projects"),
                        count(&row, "pendingEvents")
                    ),
                }));
            }
            Err(error) => checks.push(json!({"name": "readiness", "status": "fail", "detail": error.to_string()})),
        }
    }

    let dev = parse_dev_vars(&engine.config);
    let resolved = resolved_vars(config, &dev);
    match resolved.get("APP_LOCALE") {
        Some((_, source)) => {
            checks.push(json!({"name": "locale", "status": "pass", "detail": format!("APP_LOCALE set via {source}")}))
        }
        None => checks.push(json!({"name": "locale", "status": "fail", "detail": "APP_LOCALE is not set"})),
    }
    let version = resolved.get("_APP_OPENSSL_KEY_CURRENT").map(|(value, _)| value.as_str()).unwrap_or("1");
    match version.parse::<u32>() {
        Ok(version) if version > 0 => {
            let name = format!("_APP_OPENSSL_KEY_V{version}");
            match resolved.get(&name) {
                None => checks.push(json!({
                    "name": "encryption",
                    "status": "fail",
                    "detail": format!("{name} is not set"),
                })),
                Some((value, _)) if value.is_empty() || value.as_str() == INSECURE_KEY => checks.push(json!({
                    "name": "encryption",
                    "status": "fail",
                    "detail": format!("{name} is empty or the shipped placeholder"),
                })),
                Some((_, source)) => checks.push(json!({
                    "name": "encryption",
                    "status": "pass",
                    "detail": format!("{name} set via {source}"),
                })),
            }
        }
        _ => checks.push(json!({
            "name": "encryption",
            "status": "fail",
            "detail": "_APP_OPENSSL_KEY_CURRENT is not a positive whole number",
        })),
    }
    let environment =
        resolved.get("_APP_ENV").or_else(|| resolved.get("APP_ENV")).map_or("development", |(value, _)| value.as_str());
    checks.push(json!({
        "name": "environment",
        "status": if environment == "production" { "pass" } else { "warn" },
        "detail": if environment == "production" {
            "_APP_ENV is production".to_owned()
        } else {
            "_APP_ENV is not production (local development profile)".to_owned()
        },
    }));
    let abuse = resolved.get("_APP_OPTIONS_ABUSE").map_or("disabled", |(value, _)| value.as_str());
    checks.push(json!({
        "name": "abuse",
        "status": if abuse == "enabled" { "pass" } else { "warn" },
        "detail": if abuse == "enabled" {
            "abuse protection is enabled".to_owned()
        } else {
            "abuse protection is disabled".to_owned()
        },
    }));

    let failures = checks.iter().filter(|check| check["status"].as_str() == Some("fail")).count();
    write_record(
        &mut io::stdout().lock(),
        &json!({
            "command": "doctor",
            "status": if failures == 0 { "pass" } else { "fail" },
            "checks": checks,
        }),
    )?;
    if failures > 0 {
        return Err(format!("doctor found {failures} failing check(s)").into());
    }
    Ok(())
}
