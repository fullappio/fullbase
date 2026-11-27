# Observability and queue-failure configuration

| | |
|---|---|
| Scope | The Rust/Cloudflare target in `crates/fullboard/worker`, not the PHP/self-hosted stack |
| Branch | `work/migration-rust-cloudflare` |
| Snapshot | Working tree at 2026-11-24, config at `crates/fullboard/worker/wrangler.toml` |
| Tooling | Wrangler 4.166.0 (`crates/fullboard/worker/package.json:5`), worker-build 0.8.7 |
| Status | **Config and documentation only. Not deployed.** Resource names are still the local `-local` names and the D1 id is a placeholder. |
| Companion | [`docs/operations.md`](operations.md) (on-call runbook), [`docs/deployment.md`](deployment.md) (provisioning) |

This change adds Workers Logs, trace events and a queue retry/dead-letter policy
to the Worker configuration. It changes no Rust module, binding name, migration
or resource name.

[`docs/operations.md`](operations.md) §10.1–§10.2 and the `F17`/`F18` entries in
[`docs/deployment.md`](deployment.md) describe the state **before** this change
(no `[observability]`, no `max_retries`, no DLQ). This document supersedes those
statements for the configuration; the operational caveats they list still apply
where noted below.

## 1. What the configuration now declares

`crates/fullboard/worker/wrangler.toml` (keys are stable; line numbers move):

| Key | Value | Effect |
|---|---|---|
| `[observability] enabled` | `true` | Turns on Workers Logs for the Worker |
| `[observability] redact_query_string` | `true` | Query strings are stripped from request URLs in logs and traces |
| `[observability.logs] enabled` | `true` | Console output and invocation logs are collected |
| `[observability.logs] invocation_logs` | `true` | One log entry per fetch/queue/cron invocation (status, timing, outcome) |
| `[observability.logs] persist` | `true` | Logs are retained in Cloudflare's observability platform for dashboard queries |
| `[observability.traces] enabled` | `true` | Trace events are emitted for invocations |
| `[observability.traces] head_sampling_rate` | `0.1` | 10% of invocations are traced |
| `[observability.traces] persist` | `true` | Traces are retained for dashboard queries |
| `[[queues.consumers]] max_retries` | `5` | A failing message is retried up to five times |
| `[[queues.consumers]] dead_letter_queue` | `fullboard-events-dlq-local` | After the last retry the message body is moved to this queue |

The existing queue name, batch size (`20`), batch timeout (`5` s), producer
binding (`EVENTS`) and binding names are unchanged.

Deliberate omissions:

- No `destinations`: nothing is pushed to Logpush or an external log sink.
- No `logs.head_sampling_rate`: defaults to `1` (every log line is kept).
- No `issues`: Cloudflare's real-time Issues feature is not enabled.
- No `retry_delay` on the consumer: retries use Cloudflare's default backoff.
- No producer or consumer binding for the dead-letter queue: Cloudflare moves
  exhausted messages there, the Worker never produces to it, and a consumer
  would need the Rust guard in §5.3.

**Plan requirement.** Workers Logs is a Workers Paid plan feature. Trace events
are an account-level capability as well; confirm the account's entitlement
before promoting this config. Without Workers Logs, only live `wrangler tail`
is available.

## 2. Local versus production names

The tracked config is local-only. Production provisioning is described in
[`docs/deployment.md`](deployment.md) §15.2 and §15.3; the queue names below are
the ones to substitute there.

| Object | Tracked config (local) | Production target |
|---|---|---|
| Worker | `fullboard` | `fullboard` (unchanged) |
| Events queue (producer + consumer) | `fullboard-events-local` | `fullboard-events` |
| Events dead-letter queue | `fullboard-events-dlq-local` | `fullboard-events-dlq` |
| D1 | `fullboard-platform-local` | `fullboard-platform` |
| R2 buckets | `fullboard-{files,functions,sites,builds,avatars}-local` | same names without `-local` |

Create the dead-letter queue **before** deploying a config that names it:

```sh
# [remote] from crates/fullboard/worker, with CLOUDFLARE_API_TOKEN/ACCOUNT_ID
npx wrangler queues create fullboard-events-dlq
npx wrangler queues list
```

Wrangler's deploy preflight only resolves queue names declared as
`queues.producers` or `queues.consumers`; it does **not** preflight the
`dead_letter_queue` value. A missing DLQ is therefore not caught by that
preflight: Cloudflare rejects a consumer that names a queue that does not exist,
and the failure surfaces while the consumer is created. Create the queue first,
and never point `dead_letter_queue` at the queue itself.

### 2.1 `[env.production]`

Wrangler treats `observability` as inheritable: an `[env.production]` section
keeps these settings without repeating them. `queues` is **not** inheritable, so
when the production environment section is added
([`docs/deployment.md`](deployment.md) §15.3), both queue blocks and the
`dead_letter_queue` must be declared there with production names:

```toml
# Example only — not in the tracked config.
[env.production]
# ...bindings, vars...

[[env.production.queues.producers]]
binding = "EVENTS"
queue = "fullboard-events"

[[env.production.queues.consumers]]
queue = "fullboard-events"
max_batch_size = 20
max_batch_timeout = 1
max_retries = 5
dead_letter_queue = "fullboard-events-dlq"
```

Renaming the queue without renaming `dead_letter_queue` (or the reverse) leaves
the consumer pointing at a queue that does not exist in that account.

## 3. Logs

### 3.1 Where logs go

- **Deployed Worker:** console output and invocation logs are persisted and
  queryable in the Cloudflare dashboard (Workers & Pages → `fullboard` → Logs,
  and the account-level Workers Observability view). Retention is set by
  Cloudflare, not by this repository.
- **Local dev:** `wrangler dev` prints to the terminal; the `[observability]`
  block only affects a deployed Worker. Local queue and DLQ state lives under
  `crates/fullboard/worker/.wrangler/state`.
- **Live tail:** `wrangler tail` streams invocations as they happen. It does not
  read the persisted history, so start it *before* reproducing an incident.

```sh
# [remote] from crates/fullboard/worker
npx wrangler tail fullboard                                  # pretty
npx wrangler tail fullboard --format=json > /tmp/fullboard-tail.ndjson
npx wrangler tail fullboard --search "Scheduled task"
npx wrangler tail fullboard --search "Failed to"
npx wrangler tail fullboard --version-id <version-id>
```

The Worker logs plain text through `worker::console_error!`; there is no
structured JSON, no request id and no trace id in the message. Record the
timestamp, route and project header by hand.

### 3.2 `--status error` is not the error signal

The Rust handlers catch their own failures:

- `fetch` maps a dispatch error to a generic `500 general_server_error` without
  logging it (`src/lib.rs`, `fetch`);
- the queue consumer logs and calls `message.retry()`, then returns `Ok(())`
  (`src/events.rs`, `consume`);
- the cron handler logs every task error and returns success (`src/workers/mod.rs`,
  `run`).

Cloudflare therefore sees these invocations as successful, and
`wrangler tail --status error` will not show them. Use `--search` on the log
text, the persisted log queries, and the health routes instead.

Messages worth searching for (exact substrings in the current code):

| Search string | Meaning | Emitted by |
|---|---|---|
| `Scheduled task` | A gated cron task failed; row is also in `platform_worker_jobs` | `src/workers/mod.rs` |
| `Could not record scheduled task` | The ledger write for a cron task failed | `src/workers/mod.rs` |
| `Failed to enqueue platform events` | Producer failed; the next cron tick retries | `src/lib.rs`, `fetch` |
| `Failed to enqueue due messages` | Messaging announce failed; cron retries | `src/lib.rs`, `fetch` |
| `Invalid platform event delivery` | Queue body failed to deserialize; not retried | `src/events.rs`, `consume` |
| `Failed to process a deployment build` | Build wake failed and was retried | `src/events.rs`, `consume` |
| `Failed to process a function execution` | Function wake failed and was retried | `src/events.rs`, `consume` |
| `Failed to prepare a messaging delivery` | Messaging plan failed and was retried | `src/events.rs`, `consume` |
| `Failed to apply schema change` | Schema job failed and was retried | `src/events.rs`, `consume` |
| `Failed to record platform event` | Outbox confirmation failed and was retried | `src/events.rs`, `consume` |
| `Failed to collect deleted file objects` | R2 GC failed; repeats every tick until fixed | `src/events.rs`, scheduled sweep |

`--search` matches the console message text, not the invocation status.

### 3.3 Query-string redaction

`redact_query_string = true` removes everything after `?` from the URL recorded
in logs and traces. This keeps OAuth callback `code`/`state` values and filter
values out of retained logs. The trade-off: a request can no longer be
distinguished by its `queries=`/`project=` parameters in the log line. The path,
method, status and timing remain; use the API response body, the D1 ledgers or a
local reproduction when the query matters. Set it to `false` only with a
reviewed decision to retain query strings.

## 4. Traces

`[observability.traces]` emits runtime-level trace events for invocations:
fetch requests, queue batches and cron ticks, sampled at 10%
(`head_sampling_rate = 0.1`). They appear in the dashboard's Workers
Observability traces view, not in `wrangler tail`.

What this is **not**:

- No OpenTelemetry, no exporter and no `destinations`.
- No custom spans or attributes. The Rust code has no instrumentation, so a
  trace shows the invocation boundary (plus any child operations the runtime
  emits on its own), not application steps.
- No request id or trace id is logged by the application; correlating a log line
  to a trace id is manual.

Raise the sampling rate deliberately: 100% tracing increases ingestion cost.
With `enabled = true` and no sampling set, the default is 1 (100%).

If the account cannot ingest trace events, delete the `[observability.traces]`
block and redeploy: Wrangler's default for traces is `enabled = false`, so the
logs configuration keeps working on its own.

## 5. Queue failure handling

### 5.1 Flow

```
EVENTS producer ──► fullboard-events-local ──► consume() ──ack──► platform_event_log / dispatched_at
                                                  │
                                                  └─retry─► ... max_retries (5)
                                                              │
                                                              ▼
                                                   fullboard-events-dlq-local
                                                   (no consumer; depth is a signal)
```

- `max_batch_size = 20` messages per batch, `max_batch_timeout = 1` second (5 s until 2026-11-27; see `production-tests.md`).
- Any handler error calls `message.retry()`; success calls `message.ack()`
  (`src/events.rs`, `consume`).
- A body that fails to deserialize logs `Invalid platform event delivery` and is
  neither acked nor retried, so it is dropped when the batch returns. This is a
  pre-existing behavior; it is not changed by the retry policy.
- After `max_retries` retries, Cloudflare moves the message to
  `fullboard-events-dlq-local`.

`max_retries = 5` is a policy choice, not a measured optimum: it gives a
transient D1 or rate-limit failure more attempts than Cloudflare's default of 3,
then stops a poison message. The D1 outbox remains the authoritative recovery
path — the DLQ is evidence, not a replay mechanism.

### 5.2 What the DLQ does and does not buy

- It preserves the failing **body** (`Delivery { id, schema, function_project,
  function_schedule, build, message_plan }`) past the retry limit, so a poison
  message can be identified instead of vanishing.
- It does not replay anything. Wrangler 4.166.0 has no redrive command.
- It is not a durable archive: Cloudflare Queues retention is 4 days; a DLQ
  message older than that is gone.
- `npx wrangler queues purge fullboard-events-dlq-local` is destructive and is
  not a recovery step.

Inspect configuration and consumer state:

```sh
# [remote]
npx wrangler queues info fullboard-events-local
npx wrangler queues info fullboard-events-dlq-local
npx wrangler queues consumer list fullboard-events-local
```

`wrangler queues info` prints the queue id, producer/consumer counts and their
names; Wrangler 4.166.0 has no command that prints backlog depth. Read depth and
oldest-message age from the Dashboard's Queues metrics (or the account analytics
API).

Any non-zero DLQ depth means a message exhausted five retries: treat it as an
alert (§6) and use the outbox procedure in
[`docs/operations.md`](operations.md) §5.4 to establish what was lost.

### 5.3 Why there is no consumer on the DLQ

The Worker has exactly one `#[event(queue)]` handler
(`src/events.rs`, `consume`), and every queue bound as a consumer is routed to
it. The handler never inspects the queue name. Binding the DLQ as a second
consumer would therefore **re-execute the original event body** — dispatching a
build, a function execution or a messaging plan a second time — and retry it
again on failure. That is a correctness bug, not an observability gain, so the
DLQ is declared without a consumer.

The exact missing hook, if a DLQ consumer is wanted later:

1. In `src/events.rs` `consume`, branch on the batch's queue name before
   deserializing into `Delivery`:
   `if batch.queue() == "fullboard-events-dlq-local" { ... }`.
   `MessageBatch::queue()` already exists in the pinned `worker` 0.8.7
   (`queue.rs:22`), so no new dependency is needed.
2. Decide the DLQ action: log a dedicated, alertable line (for example
   `Dead-lettered platform event`) and `ack`, or leave the message in place.
   Never re-run the normal dispatch branches for a DLQ body.
3. Only then add the second consumer block, with `max_retries = 0` (or a small
   value) and **no** `dead_letter_queue` of its own:
   `[[queues.consumers]] queue = "fullboard-events-dlq-local"`.

Until that guard exists in Rust, do not add the consumer.

## 6. Signals and recommended alerts

No alert policy, notification channel or dashboard is stored in this
repository. The thresholds below are the proposals from
[`docs/operations.md`](operations.md) §2.1 and §2.4, plus the new DLQ signal;
they must be configured in Cloudflare notification policies, an external uptime
monitor, or a scheduled D1 query. Do not present them as implemented.

| Signal | Source | Proposed trigger | Where it can be configured |
|---|---|---|---|
| Worker 5xx rate | Cloudflare Workers metrics | > 1% for 5 min | Cloudflare notification policy |
| Worker exceptions | Persisted logs / `wrangler tail --search` | Any `Scheduled task` / `Failed to process` line during a deploy or incident | Dashboard log query; external sink for paging |
| Cron success | D1 `platform_worker_jobs.last_success_ms` | `failures >= 3`, or stale > 2× the task interval (§2.3 of the runbook) | Scheduled D1 query + external alert |
| Event backlog | D1 `platform_outbox` | `pending > 100`, or oldest row > 30 min | Scheduled D1 query |
| Queue backlog | Cloudflare Queues | Backlog > 100, or oldest message > 5 min | Cloudflare notification policy |
| **Dead-letter queue** | Cloudflare Queues `fullboard-events-dlq-local` | **Depth > 0** | Cloudflare notification policy |
| D1 availability | `GET /v1/health/db` | 3 consecutive failures | External uptime monitor |
| Object storage | `GET /v1/health/storage` | 2 consecutive failures | External uptime monitor |
| List cache | `GET /v1/health/cache` | 2 consecutive failures | External uptime monitor |
| Realtime fan-out | `GET /v1/health/pubsub` | 2 consecutive failures | External uptime monitor |
| Messaging failures | `GET /v1/health/queue/failed/v1-messaging` | Any 503 (`QUEUE_THRESHOLD` = 5000) | External uptime monitor |
| Mail backlog | D1 `platform_worker_jobs` row `mail.backlog` | Backlog > 100 for 1 h, or a `failed` delivery state | Scheduled D1 query |
| Webhook delivery | D1 `platform_webhook_deliveries.status` | `failed > 0` for 1 h | Scheduled D1 query |
| Certificate expiry | `GET /v1/health/certificate` | 30/14/7 days before expiry | External uptime monitor |
| D1 / R2 / DO health | Cloudflare account metrics | Any probe failure; D1/R2 error spikes | Cloudflare notification policy |

Two limits to keep in mind:

- **No log-based paging.** Cloudflare's own notifications cover platform metrics
  (errors, CPU, queue backlog), not a specific log line. Paging on
  `Scheduled task ... failed` needs an external sink (Logpush via
  `[observability.logs] destinations`) or a scheduled query; neither is
  configured here. Because the cron handler never fails the invocation, the
  `platform_worker_jobs` query is the reliable cron signal.
- **`/v1/health` always passes.** It is dependency-free by design; probe the
  per-dependency routes in the table instead
  ([`docs/operations.md`](operations.md) §2.2).

## 7. Verifying the configuration

All commands run from `crates/fullboard/worker`.

### 7.1 Parse the config with Wrangler's own reader

```sh
# [repo] reads wrangler.toml; does not build, deploy or contact Cloudflare
node -e '
const { unstable_readConfig } = require("wrangler");
const c = unstable_readConfig({ config: "wrangler.toml" });
console.log(JSON.stringify({ observability: c.observability, consumers: c.queues?.consumers }, null, 2));
'
```

Expected output includes `"enabled": true`, `"redact_query_string": true`, the
log and trace blocks, `"max_retries": 5` and
`"dead_letter_queue": "fullboard-events-dlq-local"`.

### 7.2 Config-only dry run (no Rust build)

`wrangler deploy --dry-run` in the Worker directory runs `[build].command`,
which is the full `worker-build`. `--no-bundle` does **not** skip it (verified
with a probe: a custom build command still executes). Use the build-stripped
copy from [`docs/operations.md`](operations.md) §9.1 instead:

```sh
# [repo]
W=/tmp/fullboard-observability
rm -rf "$W"; mkdir -p "$W"
sed '/^\[build\]/,/^$/d' wrangler.toml > "$W/wrangler.toml"
ln -s "$PWD/entry.mjs" "$PWD/build" "$PWD/migrations" "$PWD/node_modules" "$W/"
(cd "$W" && ./node_modules/.bin/wrangler deploy --dry-run --no-bundle --outdir "$W/out")
```

Pass criteria:

- exit code 0 and `--dry-run: exiting now.`;
- no `WARNING Processing ... configuration` block (an unknown key produces
  `Unexpected fields found in ...`, for example `Unexpected fields found in
  observability field` or `Unexpected fields found in queues.consumers[0]
  field`);
- the binding list still shows `env.EVENTS (fullboard-events-local)` and the
  other bindings unchanged.

This validates the config shape only. It does not validate that the bundle
imports resolve, because `--no-bundle` uploads `entry.mjs` alone. The direct form
`wrangler deploy --dry-run --outdir /tmp/fullboard-observability` was not run for
this change: it executes `[build].command` and therefore a full `worker-build`.

### 7.3 Full preflight (runs the Rust build) — not run for this change

```sh
# [repo] release gate; slow
npx wrangler deploy --dry-run --outdir /tmp/fullboard-dry
```

Use this before a real deploy, after the build artifacts are current. It is the
only preflight that exercises `worker-build` plus the full module upload.

### 7.4 After deploy

```sh
# [remote]
npx wrangler deployments status
npx wrangler queues info fullboard-events-dlq
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs ORDER BY name;" --yes
curl -s "$BASE/v1/health/db"
```

Then check in the dashboard that the first cron tick and a test request appear
in Workers Logs, that traces show sampled invocations, and that the DLQ depth is
0. A fresh `last_success_ms` confirms the config did not break consumption.

## 8. Remaining gaps

1. **No DLQ consumer / no Rust guard.** The queue is declared and receives
   exhausted messages, but nothing reads it. The required change is described in
   §5.3.
2. **No alerts or dashboards in the repository.** §6 is a proposal; nothing
   pages today.
3. **No Logpush or external log sink.** `destinations` is unset, so logs live
   only in Cloudflare's observability platform, with Cloudflare-managed
   retention.
4. **No application instrumentation.** Traces are runtime-level and 10% sampled;
   there are no custom spans, metrics, request ids or trace ids in log lines.
5. **Cron failures are invisible to Cloudflare.** The scheduled handler returns
   success even when every task fails; only `platform_worker_jobs` and the
   persisted `Scheduled task ... failed` log lines record it.
6. **Paid-plan dependency.** Workers Logs is a Workers Paid plan feature; trace
   events depend on the account's entitlement. Without Workers Logs, only live
   tailing remains.
7. **Local names and placeholder D1 id.** The production deploy still needs the
   rename in §2, the real `database_id`, and the DLQ created before the first
   deploy.
8. **No queue archive or redrive.** Recovery for a lost event is the D1 outbox
   ([`docs/operations.md`](operations.md) §5.4), not the queue.
9. **Existing health blind spots.** `GET /v1/health` never checks a dependency,
   `GET /v1/health/storage` does not probe `AVATARS`, and
   `GET /v1/health/version` is a static API version rather than a build id.