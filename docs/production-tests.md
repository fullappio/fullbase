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

## 5. k6 load campaign — 2026-11-28

On the owner's request ("tests de charge complets avec les meilleurs outils open source"), the
load was rerun with **k6 v2.4.0** (checksum verified) and a full-surface script,
`crates/fullboard/migration/fixtures/load/k6-full.js`: 30 weighted operations over health,
locale, avatars, TablesDB (list, equal/range queries, get, create, update, delete), legacy
documents, DocumentsDB, storage (metadata, download, view, WebP preview, upload), users,
teams, functions (list, sync execution), messaging, GraphQL; a client-auth scenario (email
session, account, JWT, logout); and 20 realtime sockets counting the row events the workload
writes. Two seeded tenants (1,000 rows, 200 documents, 21 files, 50 users, a ready function
each), client in ZRH, D1 primary in WEUR. Evidence (untracked): `/tmp/opencode/k6-*`.

### 5.1 Ramp (10 → 800 req/s in one-minute steps)

| Worker | Changes | Error-free up to | First errors | Successful req/s once overloaded |
|---|---|---|---|---|
| `fea8ab9902` | outbox claims (0202), per-batch outbox settlement | ~58 req/s | 0.57 % at 59, 19 % at 70 | ~35 |
| `c76739fe98` | + 3 s isolate cache of project settings and keys | ~59 req/s | 6.5 % at 69 | — |
| `639643fcf9` | + record read schema cached per revision, one round trip; 10 s settings cache | **~75 req/s** | 1.9 % at 79, 5.8 % at 85 | **~120** |

Above the ceiling every route fails fast with **503 `general_service_unavailable`** and
`Retry-After: 2` (D1 overload), not 500.

### 5.2 Soak (~70 req/s for 15 min) and spike (10 → 200 → 10 req/s)

| Worker | Soak | Spike | After the spike (12 req/s) | Realtime |
|---|---|---|---|---|
| `4cb740a430` | 0 % for 6 min, then 0.2–4.4 %; 0.89 % overall | 61 % errors | 16 % errors for 2 min | 14,810 events; socket p95 25 s |
| `591bb726b7` (5 consumers, realtime settings cached in the object) | **0 % for 11 min**, then 0.5–3.8 %; 0.71 % overall; rows.list p50 86 ms | 58–62 % errors | 15–16 % for 2 min | **46,399 events**; socket p95 12.8 s |

### 5.3 Defects found by k6 and fixed

| Defect | Fix |
|---|---|
| Every write republished up to 100 pending events of its project: a burst flooded the queue (114,547 outbox state reads in an hour), overloaded D1, and the Cron drained the backlog at 100 rows a minute | `0dfef73187`: publish claim (`published_at_ms`, migration 0202), Cron republishes stale claims only, up to 1,000 a tick |
| The consumer spent about five D1 round trips per event, so a 1 req/s seed got 503s | `fea8ab9902`: one state read and one confirmation per batch; function fan-out only for projects with an event-triggered function |
| A cleanly closed realtime socket ended in an abnormal 1006 after ~13 s | `2793ffbd3a`: `websocket_close` echoes the client's code |
| Socket upgrades queued on the object's serial lock behind each other and behind event pulses (0.5–4 s, later up to 60 s) | `2793ffbd3a`: read-only checks before the lock; `591bb726b7`: project settings kept 5 s in the object |
| Schema creations waited behind the event queue (columns 6–17 s) | `0dfef73187`: a creation is applied inline in its request; deletes and updates stay asynchronous like the reference (`4cb740a430`) |

### 5.4 Conclusion

The Workers tier was never the limit: every failure traced to the single D1 primary (about
450–500 statements a second for this mix). The optimizations above raised the error-free rate
from ~58 to ~75 req/s and roughly tripled the successful throughput under overload, but a
single shared SQLite cannot reach the owner's target. The owner chose to continue with
per-project storage: [`per-project-storage.md`](per-project-storage.md).

### 5.5 Per-project storage on Cloudflare (stage 2, `52ded75763`)

Deployed as Worker `7dbe57a8` with `_APP_PROJECT_STORAGE = "prefix:prod-load-"`: only the
two k6 tenants live in their own `ProjectStore` objects (D1 keeps their shared row and no
data; the smoke project and the owner's projects stay on D1). The seed — TablesDB, legacy
databases, DocumentsDB, files, users and a built function — ran entirely in the stores. Same
k6 script and ramp as §5.1:

| Storage | Error-free up to | At 290–320 req/s | p95 latency near the top |
|---|---|---|---|
| Shared D1 (`93a15ba4b6`) | ~59 req/s | 57–62 % errors (503) | 0.4–0.7 s |
| **One store per project** | **~215 req/s** | 0.2–0.8 % errors | ~24 s (queueing) |

The smoke profile passed with 0 failed requests and 514 realtime events from the stores. Each
store serializes its project's requests, so a single object takes about 100–150 req/s of this
mix before requests queue; the ceiling is now per project instead of platform-wide. The only
failing requests in the ramp were `account.get/jwt/logout` 401s once more than ten sessions of
the single test user were open at once: the reference session limit (10 per user) revoking
the oldest, a property of the test, not of the store.

### 5.6 Moving an existing D1 project into its store on Cloudflare (stage 4, `34c1bbe0c6`)

A project created on D1 was seeded with a TablesDB table of 1,200 rows and a fulltext index,
a user and a file, then queued in `platform_store_migrations`. The production Cron moved it:

| Time (UTC) | State | Requests for the project |
|---|---|---|
| 04:09 | `draining` | 503 `general_service_unavailable`, `Retry-After: 30` |
| 04:11–04:17 | `copying` (5,330 rows) | 503 |
| 04:17 | `switching` | 503 |
| 04:19–04:22 | `cleaning`, then `done` | 200 from the store |

A first deployment (`8c14bf833f`) stayed in `copying` without copying a row: planning the copy
read each table's foreign keys separately, which exceeded a Cron step's budget on Cloudflare;
`34c1bbe0c6` plans it in three statements and the queued move resumed where it was. After the
move, the list, the fulltext search, the row, the user and the file's bytes answered byte for
byte as before, a new row was written (201), and D1 kept the project's shared row (`storage =
store`) and none of its data.

### 5.7 Every new project in its own store (owner decision 15, `5b9f7350`, `953be2b2`)

The owner chose not to migrate: the existing projects were test projects and were deleted, and
`_APP_PROJECT_STORAGE = "store"` now gives every new project its own store. On that
deployment:

| Lane | Result |
|---|---|
| k6 ramp (two store tenants) | error-free to **~223 req/s**; ≤ 2 % errors up to 260 req/s |
| Console journeys (project created in the Console, so in a store) | **33 / 33** steps, screenshots in `/tmp/opencode/prod-allstore*/console/` |
| API smoke | 84 / 86 on `5b9f7350`, then **86 / 86** on `953be2b2` |

The two failures on `5b9f7350` were a routing defect: a project adopted by its store on one
isolate was routed to D1 for up to a minute by isolates whose cached list of store projects
predated it, so its first key requests answered 401 (`/project/variables`, `/proxy/rules`).
`953be2b2` routes each project by its own storage lookup (once a minute per isolate and
project, 5 s for an unknown id).

### 5.8 Raising one project's ceiling (2026-11-28, one tenant, 16 replicas at most)

k6 ramp (`fixtures/load/k6-full.js`, `ramp`) on **one** store project; each row is a deployed
commit. "Error-free to" is the last 30-second step under 0.1 % errors.

| Commit | Change | Error-free to |
|---|---|---|
| `439d7cbff1` | read replicas, synchronous shipping in rounds | ~140 req/s |
| `e0840f2736` | event tables stay on the primary; only changed columns applied | ~140 req/s (writes p50 2.6 s) |
| `76daaf46` | one shipment chain per replica, bounded wait | ~320 req/s, but 401 right after a session (stale replica) |
| `54d0f194ea` | read leases: linearizable replica reads | ~414 req/s, no stale read |
| `38d8635a47` | realtime in its own object per project | **~541 req/s** |
| `9fee38da2a` | record pages read in index order (0205) | ~465 req/s (same primary bound) |
| `6f94c97940` | replicas scaled 4 → 16 with the read load | ~366 req/s: the ramp doubles each minute and replicas came in 1–2 minutes late |

Session consistency (`_APP_STORE_CONSISTENCY = session`, Cloudflare D1's read-replication model,
owner decision of 2026-11-28), same ramp with 32 API clients:

| Commit | Change | Error-free to |
|---|---|---|
| `0363035955` | writes do not wait for replicas; per-client bookmarks | ~394 req/s; a write's primary call fell from ~220 ms to ~45 ms |
| `920533f26d` | shipments coalesced every 50 ms; behind replicas pull | ~173 req/s, with 401s after sign-in again |

Back on strict consistency with 16 replicas, every change of the day deployed (`920533f26d`,
production settings `79864bd9`): **error-free to ~614 req/s**, 0.05 % at ~637 and 0.30 % at
~684 req/s, no 503. The only failures were 54 `account.logout` 401 and `account.jwt` 404 at the
peak: every k6 auth client signs in as the same user, and the reference keeps at most 10 sessions
per user, deleting the oldest. Report screenshot: `/tmp/opencode/k6-shots/k6-strict16-1646.png`.

Replica autoscaling on the same code (`cf56f78aa5`), 4 to 16 replicas at 40 reads a second
each: error-free to ~449 req/s, then 503s while new replicas took their first copy at the next
step of the ramp (load doubling each minute). Production keeps 16 replicas
(`_APP_STORE_REPLICAS_MIN = 16`); autoscaling saves replica traffic at rest, not peak capacity.

Replica proof on the final commit (`f20d7256a9`), screenshot
`/tmp/opencode/k6-shots/replica-proof-final.png`: 11/11 scenarios, including replica scaling
with the read load and both session-consistency scenarios (own writes, sign-in).

The disabled modes also ran end to end in the Console, locally (Wrangler `--local`, candidate
bundle `cf56f78aa5`, `apps/console/scripts/candidate-screens.sh` with
`_APP_PROJECT_STORAGE = store`, `_APP_STORE_CONSISTENCY = session`, 1 to 4 replicas at 5 reads a
second): 6/6 journeys, 33 screenshots in `/tmp/opencode/console-session/` (rows grid, file preview,
realtime connected); the run created 6 `ProjectStore` objects (primary and replicas),
3 `StoreBookmarks` and 3 `ProjectRealtime`.

Local load run of the same disabled modes (Wrangler `--local`, session consistency, 1 to 4
replicas at 5 reads a second, TablesDB reads and writes from 8 API keys, 5 → 60 req/s): 8,961
requests, **0 failed**, p95 349 ms, and every client read its own new row at once (1,162 / 1,162
checks); the primary scaled to 4 active replicas, all at the same log position. Report screenshot
`/tmp/opencode/k6-shots/local-session-load.png`.

Session consistency did not raise the mix's ceiling: with writes no longer waiting, replicas
were behind their clients' bookmarks more often, and the pulls and fallbacks went back to the
single primary. Production was set back to strict consistency with 16 replicas
(`_APP_STORE_CONSISTENCY = strict`, `_APP_STORE_REPLICAS_MIN = 16`); the session code stays,
off, with its proofs (`project-store-replica-proof.mjs`).

Other measurements on the same deployments:

- writes alone (`rows.create`, 150 concurrent clients): **~230 a second, no error**, bounded by
  the primary's durable commits, not its CPU (64 % busy);
- the primary read ~1,400 rows per call before `7cf89776c4`: a record deletion's cascade
  visited every record of the store (fixed, `sql-index-proof`);
- a 25-row record page read 21,440 rows of an 8,000-row table before `9fee38da2a`, ~5,400 after
  (the remaining 5,000 is the reference's capped `total`, `APP_LIMIT_COUNT`);
- above the ceiling the store answers 503 with `Retry-After` (store errors now carry a D1 cause).

The ceiling is the project's single primary (writes, the event queue consumer, shipping and lease
renewals). Raising it further needs the writes split over several primaries (per-table sharding,
`per-project-storage.md` §8).
