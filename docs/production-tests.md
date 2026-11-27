# Production tests — 2026-11-27

Tests run against the Cloudflare deployment (https://fullboard.mbza.workers.dev, Console
https://fullboard-console.mbza.workers.dev), on the owner's request, with the owner's console
account (credentials read from files, never printed or stored in the evidence). Each run created
throwaway projects in the owner's organization and deleted them at the end.

These are candidate-only measurements on production, not parity evidence (`testing-strategy.md`).

## 1. Runs

| Run | Worker version / candidate | What ran | Evidence (local, untracked) |
|---|---|---|---|
| 1 | `b005ef0f` / `3dcefc20ea` | Console journeys, API smoke, nominal load | `/tmp/opencode/prod-tests-2137/` |
| 2 | `97eb9ca1` / `7cdf6e007a` (fixes below, consumer ceiling 2) | Console journeys, API smoke, load seed | `/tmp/opencode/prod-tests-2-2223/` |
| 3 | `c19f3ae8` / `c4451ea98c` (consumer ceiling 20) | API smoke, nominal load, 60 s peak | `/tmp/opencode/prod-tests-3-2246/` |
| 4 | `c19f3ae8` | Load seed for a below-ceiling run (did not complete, §4) | `/tmp/opencode/prod-tests-4-2256/` |

Commands: `apps/console/e2e/candidate-screens.spec.ts` in its production lane
(`CANDIDATE_SIGN_IN_EMAIL_FILE`/`_PASSWORD_FILE`, production URLs), a session-scratchpad API
driver (projects, all-scope key, 86 checks), and `fixtures/load/load.mjs --allow-remote-origin`
with two seeded tenants (800 documents and 16 files each).

## 2. What works

**Console (run 2): 6/6 journeys, 33/33 steps** with a screenshot each: sign-in, project creation,
users (create, list, detail), TablesDB (database, table, varchar and integer columns, two rows,
grid), storage (bucket, upload, preview, download bytes), functions, sites, messaging topic,
API key creation, and realtime (console channel and the playground socket). The only failing
API calls left are Cloud-only routes the Console tolerates (`/v1/console/plans`,
`/v1/account/consents`, `/v1/tablesdb/{id}/migrations` → 404).

**API (run 3): 86/86 checks.**

| Area | Checks | Notes |
|---|---|---|
| Health, locale, avatars | 25 | PNG initials, QR, flags, favicon fetch |
| Security | 6 | no key / wrong key / other project's key → 401, unknown project → 404, `/health/stats` root-only, CORS with credentials from the Console origin |
| TablesDB | 26 | 7 column types, index, rows (single, bulk), queries, PATCH, PUT upsert, increment, 409 conflict, 400 structure, transaction commit, list cache `miss` then `hit` |
| Legacy databases, DocumentsDB, VectorsDB | 3 | create and read |
| Storage | 9 | multipart, identical bytes, public view, WebP preview, 12 MB chunked upload, range 206, SVG sanitized |
| Users, teams, account | 9 | user sessions, labels, prefs, membership; client sign-up, cookie session with `X-Fallback-Cookies`, JWT, anonymous, logout; recovery mail answers 503 `general_smtp_disabled` (owner decision 12) |
| Realtime | 1 | row event received 1.2 s after the write |
| Functions | 3 | upload → native build ready, sync execution (0.1 s), async execution, guest execution |
| Sites, messaging, GraphQL, variables | 4 | static site deployment ready; topic and draft e-mail; `localeListCountries` |

## 3. Defects found and fixed

| Defect | Seen in | Fix | Evidence |
|---|---|---|---|
| A row write on a table with an `email` or `url` column answered **501** `general_query_unsupported` | run 1 smoke (cascaded into 7 failed TablesDB checks) | `78e091fddf`: the reference `Email` and `URL` format validators, and the reference description after `has invalid format.` for every format | `records::schema` unit test; run 3 smoke |
| The Console's user page got **401** on `GET /v1/users/{id}/sessions`; the identities list had the same key-only gate. The reference allows console admins (`auth: [ADMIN, KEY]`) | run 1 network log | `78e091fddf`: both routes use the shared `project::GRANTED` predicate | `console-admin-proof.mjs` scenario `admin_mode_user_sessions_and_identities`; run 2 network log |
| New columns became available **4–5 s** after creation, the queue's 5 s batch window; a Console row created right after a column failed with `Unknown attribute` | run 1 Console step 25 | `00f16b4315`: `max_batch_timeout = 1` | run 2 Console 33/33 |
| A 90 req/s load let the consumer scale to about 60 concurrent invocations and replay failed batches at once: **D1 reported overload** for every request, including `/v1/health/version`, for about three minutes after the load stopped; project deletions answered 500 meanwhile | run 1 load (`wrangler tail`: 1,960 `D1 DB is overloaded` errors in 45 s) | `00f16b4315`, `c4451ea98c`: `retry_delay = 30`, `max_concurrency = 20` (2 was too few: a seed kept columns in `processing` for minutes) | run 3: no outage after the load; health 10/10 right after it |

Local verification of the fixes: `cargo test -p fullboard-worker` 286/286; the
`console-admin`, `session-lifecycle` and `account-flow` proofs pass on the rebuilt bundle.
Candidates `7cdf6e007a` and `c4451ea98c` were frozen and verified before deployment (same
migrations as `3dcefc20ea`; `c4451ea98c` changes only `wrangler.toml`).

## 4. What does not work (open)

| Limit | Measurement | Consequence |
|---|---|---|
| **D1 request ceiling** | Run 3 nominal: a flat **~45 successful requests/s** (680 per 15 s window) whatever the offered rate; every request above it failed fast with 500 (74 % of 52,804 at 176 req/s offered; 90 % in the 355 req/s peak) | One `PLATFORM` database serializes every tenant. The ceiling is below the 50–100 req/s estimate in `capacity.md` §4.1. Above it the API fails rather than queues, and there is no 429 |
| **Event backlog drains slowly** | After run 3, **4,494** outbox rows were undispatched; they drained at **~40/min** (≈ 2 h): the immediate enqueue failed under overload and the Cron recovery republishes only the 100 oldest rows per minute (`events.rs`, `publish_pending`) | Every tenant's queued work waits behind the backlog: in run 4 a new project's index stayed `processing` for more than 90 s, and the deleted load projects stayed in `deleting` |
| **Column provisioning latency** | Run 3: 7 columns created in 0.8 s became available 6–17 s later, one after another | Scripts must poll the column status (the Console shows `processing`); the reference usually finishes in about a second |
| Site domains | The static site deployed `ready` with 0 proxy rules | There is no wildcard sites domain on `workers.dev` (owner decision 13), so a site has no public URL until a custom domain is configured |
| Latency from the test host | p50 110–600 ms per route in run 3 nominal, p95 300–360 ms | Includes the internet round trip from the test machine; the local envelope in `performance.md` §6.2 does not apply |

Recommended next steps, not done: let `publish_pending` drain more than 100 rows per tick and
skip rows already in flight; give schema provisioning its own queue (or priority) so a tenant's
event burst does not delay other tenants' columns; process a batch's messages concurrently;
and answer 429/503 with `Retry-After` when D1 reports overload instead of a bare 500.
