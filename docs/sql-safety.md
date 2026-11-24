# SQL Safety and Tenant Isolation — Rust Worker Audit

- **Date:** 2026-11-24
- **Scope:** `crates/fullboard/worker/src/**` and `crates/fullboard/worker/migrations/**`
- **Method:** static, read-only source review. No Rust, configuration, migration, RFC or existing document was changed. No tests, containers, network calls or external services were run.
- **Snapshot:** the working tree was being edited by another session during this audit. Findings cite the read-only snapshot taken at **2026-11-24T22:30:51Z**, content hash `fd7ca39359a68592c2fc7e1f7d076334d69d29ffa45d1b1a3e9902b30c4b6901` (269 Rust files, 104,079 lines). Line numbers can drift by a few lines in later edits; file paths and the quoted code are the stable anchors.
- **Limits:** this is a static audit of SQL construction and tenant predicates. It does not prove the absence of runtime injection through a dependency, a binding-count mistake that only the D1 engine would reject, or a logic flaw in an authorization check that is not visible in the query. No query was executed.

Severity labels:

- **High** — cross-tenant read/write or SQL injection reachable by an ordinary project credential.
- **Medium** — wrong-tenant write, or cross-tenant impact reachable under a stated precondition (console account, collision, operational failure).
- **Low** — hardening, aggregate information leak, availability/cost issue with limited direct impact.
- **Hardening** — invariant is correct today but fragile; no exploit path found.
- **No issue** — checked and found correct.

---

## Executive summary

**No SQL injection was found.** Every value predicate is bound (`?N`) through `bind_refs`/`bind`; no request-controlled string reaches a SQL literal position. All 1,349 well-formed statements were classified, and the dynamic identifiers that do exist come from static enums, validated schema keys, numeric parameter indexes, or `json_each(?)` lists.

**Tenant isolation is also strong on the HTTP surface.** Every project-scoped table is reached through a source or predicate carrying `project_id`; the 11 tables that have no `project_id` are global by design and are listed below. The console/admin exception is consistently gated by `project::GRANTED` (team membership plus role) or an explicit membership check, not by the console session alone.

The audit found **three confirmed issues** and **one confirmed defense-in-depth gap**:

1. **Migration import writes rows under the *source file's* project instead of the authorized project** — `transfer.rs:626` passes `file_project` into `store_row`, which writes `project_id` (`transfer.rs:878`). Reachable only by a console actor resolving a console-internal file, but it violates the write-tenant invariant.
2. **Upload failure after the R2 put leaves an orphaned object** — `storage/files/upload.rs:345` deletes only the D1 reservation, not the object and not a GC row. Repeatable storage/cost leak; no cross-tenant read.
3. **Instance-wide health aggregates are readable with a project `health.read` key** — `health.rs:288-293` and `337-345` count every tenant; `lib.rs:262-269` gates them with `Scope::HealthRead`.
4. **Defense-in-depth: several R2 key families are not namespaced by project** — avatars, videos, migration exports and compute sources. Access is mediated by D1 rows, so this is not exploitable today; it becomes cross-tenant the moment a key is exposed or an ID collides.

Everything else is hardening: token-only scratch tables, a hardcoded `?1` project slot in full-text search, manual JSON-path escaping in one file, and future query-builder features that are not wired yet.

### Counts

| Metric | Value |
|---|---:|
| Rust files in `worker/src` | 269 |
| Lines of Rust in `worker/src` | 104,079 |
| Files with SQL literals | 191 (179 with well-formed statements) |
| SQL string literals extracted | 1,712 |
| Well-formed SQL statements (statement-start filter) | 1,349 |
| `.prepare(` call sites | 1,182 |
| `format!`-built SQL literals | 729 |
| `bind_refs` / `.bind` sites | 1,164 |
| `db.batch(` call sites | 192 |
| Statements containing `project_id` | 1,101 (81.6%) |
| Statements containing `json_extract` | 237 |
| Statements containing an `IN (...)` list | 157 |
| `MATCH` sites | 3 |
| `LIKE` sites | 1 |
| Distinct tables referenced | 205 |
| Tables created in migrations (regular) | 148 |
| FTS5 virtual tables | 14 |
| Regular tables without `project_id` | 11 |

---

## 1. Query surface

### 1.1 How SQL is built

The worker uses three construction styles:

| Style | Example | Safety |
|---|---|---|
| Constant statement + bound values | `db.prepare("SELECT ... WHERE project_id=?1 AND id=?2").bind_refs(...)` | Safe by construction |
| `format!` with **static fragments** | `format!("... WHERE project_id = ?1 AND {gate}")` where `gate` is a `const &str` or a match arm | Safe if the fragment is static |
| `format!` with **schema-derived identifiers** | `format!("json_extract(response, '$.\"{name}\"')")` after `valid_id(name)` / `valid_key(name)` | Safe under the key validator; fragile if the validator changes |

There is **no** `format!` site that interpolates a request body value, path segment, header, query parameter or search term into a SQL literal position. Values always become `?N` placeholders and are bound as text, integer, real, null or blob.

The one place where a value-shaped token reaches SQL is the **parameter index**: `format!("?{}", parameter + values.len() + 1)`. Those operands are `usize` counters, not input.

### 1.2 Dynamic identifiers — complete list

| Identifier | Source | Validation | Verdict |
|---|---|---|---|
| Table names | `Catalog`, `Family`, `Kind`, `Entity`, `Owner`, `SegmentOwner`, fixed string arrays | `match` / `&'static str` | Safe |
| Column names in `ORDER BY`, `GROUP BY`, `HAVING` | `Field::sql()`; `Field` built from a `match` over catalog + attribute name | `Field::parse` rejects unknown names | Safe |
| Record attribute paths | `record_field` / `document_path` | `valid_id` (≤36, alnum `._-`) or per-segment whitelist (alnum `_ -`, `.` separators, ≤256) | Safe; no quote/backslash admitted |
| Schema keys (indexes, attributes) | Stored `platform_collection_schema.key` | `valid_key` (≤36, first alnum/`_`, then alnum `._-`) at creation | Safe |
| Aggregate / `HAVING` aliases | `Wire.alias` | `valid_alias` (≤128, first alnum, then alnum `_- .`) + `quote_alias` doubles `"` | Safe |
| FTS table names | `search()` match arms | `&'static str` | Safe |
| `IN` lists | `json_each(?N)` | Bound JSON array | Safe |
| Object keys (R2) | `identifiers::mutation_token()` / `unique()` or project prefix | See H9 | Safe for SQL; see H9 |
| `LIMIT` / `OFFSET` | `i32` from `integer()` | `as_i64`, `i32::try_from` | Safe |

### 1.3 JSON paths and `json_extract`

There are 237 statements using `json_extract`; 224 of them build the path from a constant. The remaining JSON paths are:

- `document_path(name)` (`database_queries.rs:404`): segments limited to ASCII alphanumeric, `_`, `-`; the whole name is ≤256 chars; `.` is replaced by `"."` inside a quoted segment. `"`, `'`, `\`, `[`, `]`, `$` are rejected.
- `json_path(key)` (`schema_writes.rs:1154`): `format!("$.{}", json!(key))`, which is correctly quoted and escaped.
- `serde_json::json!` in `records/writes/deletes.rs:109,145,333` and `records/writes.rs:1323` — correctly quoted.
- One outlier: `records/writes/relations.rs:238` uses manual `"` escaping; see H3. It is safe only because `valid_key` excludes `"` and `\`.

`json_extract` cannot execute SQL; the risk it carries is path traversal inside a row (reading a different attribute) or a malformed-path error. The quoted-segment construction prevents both.

### 1.4 Search, LIKE and `MATCH`

- FTS5 expressions are built by `fulltext_expression()` (`database_queries.rs:1537`) and `search()` (`database_queries.rs:1312`). Terms are split on non-alphanumerics, wrapped in FTS5 quotes, internal `"` doubled, and the whole expression is bound as a parameter. The `MATCH` operand is never concatenated.
- The only `LIKE` is in the videos catalog (`videos/query.rs`, `search()` and the `startsWith`/`endsWith`/`contains` operators). `escape_like` escapes the wildcard characters and the statement uses `ESCAPE '\'`; the pattern is bound.
- `platform_record_search` (FTS5, migration `0103`) is the only FTS table that carries tenant columns, and `compile_search` filters `project_id`, `database_id`, `collection_id`, `record_id` and `attribute`. The other FTS tables (`users`, `teams`, `memberships`, `projects`, `proxy_rules`, `compute`, `messaging`) return `rowid`s to an outer query that is already project-scoped; no FTS row is returned directly.

---

## 2. Tenant-isolation matrix

### 2.1 Per-domain matrix

Counts are approximate; they overlap where a statement touches two domains. "Project predicate" means the statement names `project_id` or reads from a source/CTE that does.

| Domain | Tables touched | Statements | With `project_id` | Verdict |
|---|---:|---:|---:|---|
| Accounts / auth | 17 | 256 | 232 | Scoped by `project_id` + `user_id`; global cleanup statements are worker-only |
| Projects / console | 5 | 171 | 105 | `platform_projects.id` **is** the tenant key; `GRANTED`/team checks on every write |
| Teams / memberships | 5 | 64 | 56 | Scoped by `project_id`; invitation/acceptance paths scoped |
| Databases / records | 11 | 188 | 160 | `RECORD_KEY`, `RECORD_SCOPE`, `ADDRESS`, `ENTRY` all carry project; see §3.1 for migration import |
| Storage | 6 | 81 | 46 | File/bucket/token rows scoped; GC and parts are global by key (server-generated) |
| Compute | 18 | 121 | 105 | Resources/deployments/variables scoped; global GC tables keyed by server-generated object key |
| Messaging | 14 | 73 | 70 | Every delivery plan/recipient/target join carries `project_id` |
| Realtime / presence | 3 | 18 | 17 | Presence list and writes scoped; realtime ACL is project-derived |
| Transactions | 12 | 84 | 75 | `selection`/`gate` always include `t.project_id=?1`; scratch tables token-only (H1) |
| VCS / reviews | 13 | 52 | 48 | Installation/repository/review rows scoped; webhook fan-out is cross-tenant by design (H4) |
| Alerts / notifications | 5 | 40 | 39 | Monitors/alerts scoped; evaluator is a global worker that writes back to each monitor's project |
| Videos | 8 | 43 | 41 | Videos/renditions/captions/timelines all scoped by `project_id` |
| Proxy | 5 | 40 | 28 | Rules/hostnames scoped; hostname table is globally unique by domain and ownership-token gated |
| Migrations | 2 | 19 | 14 | Provider jobs scoped; import write-target bug (§3.1) |
| Outbox / events | 3 | 137 | 123 | Outbox has `project_id`; global integer IDs are worker-only |
| Infra / workers | 10 | 47 | 25 | Cleanup/GC/worker tables are global by design |

### 2.2 Tables without `project_id` (11) and why they are safe

| Table | Key / tenancy | Why it is safe |
|---|---|---|
| `platform_projects` | `id` is the project ID | The tenant registry itself; access is `id=?1 AND GRANTED` or a console team check |
| `platform_project_sequence` | `project_id` is the PK value | Per-project counter |
| `platform_event_log` | `outbox_id` → outbox row | Worker-only dedupe ledger; no HTTP route |
| `platform_worker_jobs` | `name` | Scheduler state |
| `platform_realtime_acl` | Derived from outbox project | Realtime ACL cache; consumers resolve project first |
| `platform_storage_gc` | Global `object_key` | Keys are server-generated (128-bit token or project-prefixed); never client-supplied |
| `platform_storage_parts` | `(object_key, number)` | Object key is fetched through a project-scoped `platform_storage_files` row |
| `platform_storage_upload_gc` | `(object_key, upload_id)` | Server-generated multipart state |
| `platform_record_create_batch` / `platform_record_batch` | `(token, position)` | Opaque 128-bit token; see H1 |
| `platform_record_operator_rows` | `(token, phase, position)` | Token belongs to `platform_record_operator_runs`, which **does** have `project_id`; verify/publish check it |
| `platform_oidc_jwks` | `url` | Shared JWKS cache; not tenant data |

### 2.3 Console / admin exceptions — checked one by one

Every `console_proof()` call site was traced to its downstream authorization:

| Route | Admin path check | Verdict |
|---|---|---|
| Records / databases / collections (`databases.rs:114`, `records.rs`) | `Grant::authenticate` → `GRANTED` (`project.rs:42-72`) | Scoped |
| Webhooks (`webhooks.rs:302`) | `Grant::permitted` → `GRANTED` (`webhooks.rs:189-198`) | Scoped |
| Alerts (`alerts.rs:202`) | `SELECT {GRANTED}` (`alerts.rs:209`) | Scoped |
| Reviews (`reviews.rs:258`) | `SELECT ... WHERE id=?1 AND GRANTED` (`reviews.rs:262`) | Scoped |
| VCS (`vcs.rs:440`) | `SELECT ... AND {GRANTED}` (`vcs.rs:447-453`) | Scoped |
| Migrations (`migrations.rs:150`) | `SELECT 1 WHERE {GRANTED}` (`migrations.rs:156-168`) | Scoped |
| Messaging (`messaging.rs:122`) | `grant.current` → `GRANTED` for console actors | Scoped |
| Avatars (`avatars/photo.rs:176`) | Explicit team membership query (`avatars/photo.rs:184-194`) | Scoped |
| Usage (`usage.rs:177`) | Explicit membership query (`usage.rs:190-204`) | Scoped |
| Embeddings (`embeddings.rs:165`) | Explicit membership query (`embeddings.rs:173-190`) | Scoped |
| Project directory (`project/directory.rs`) | `team_access` (member/writer/owner) and `CAN_READ` | Scoped |
| Health (`lib.rs:262-269`) | `Scope::HealthRead`, no project data except aggregates | §3.2 |

`GRANTED` (`project.rs:42-72`) is not just "console session": it requires a confirmed membership in the target project's team, a permitted role, the project `$permissions` grant, an enabled console user, MFA factors, and an unexpired session. A console session with no membership gets the same `project_not_found`/`unauthorized` answer as a foreign project. This closes the obvious "any console account is global admin" concern.

### 2.4 Foreign-key / join review

Every join to a multi-tenant table was inspected. Two joins initially looked unscoped and were confirmed safe:

- `project/compute/variables.rs:219` — `v ON v.sequence=p.sequence` followed by `v.project_id=?1`; both sides are project-filtered, so a collision can only produce a missing row, never another tenant's value.
- `compute_catalog.rs:47` — correlated subquery on `platform_compute_deployments` includes `b.project_id=r.project_id`, and the outer resource is `r.project_id=?1`.

All cascade/delete-plan joins (`records/writes/cascade.rs`) carry `(project_id,database_id,collection_id)` on both sides. All relation junction joins carry `project_id` on both sides.

---

## 3. Confirmed issues

### 3.1 Medium — Migration import writes rows under the source file's project

**Where**

- `crates/fullboard/worker/src/migrations/transfer.rs:579` — `file_project` is read from the stored migration options.
- `crates/fullboard/worker/src/migrations/transfer.rs:626` — `store_row(..., file_project, ...)` passes it as the write target.
- `crates/fullboard/worker/src/migrations/transfer.rs:789` — `store_row` names that argument `project`.
- `crates/fullboard/worker/src/migrations/transfer.rs:878` and `:890` — `INSERT INTO platform_data_records (project_id, ...) VALUES (?1, ...)` binds it as `project_id`.
- `crates/fullboard/worker/src/migrations/transfer.rs:450` — `resolve_import_file` returns `"console"` for an internal console file.

**Exploit path**

1. A console account resolves a console-internal file (`internalFile: true`, `fileId` of a file whose `actor_id` equals the caller) through `resolve_import_file` (`transfer.rs:447-452`). The function returns `("console", file)`.
2. `create_import` stores `fileProject: "console"` and the file's `objectKey` in the migration draft (`transfer.rs:135-155`).
3. `import()` passes `file_project` to `store_row` as the row's `project` (`transfer.rs:626`).
4. The insert writes `platform_data_records` with `project_id='console'` while `database_id`/`collection_id` were resolved in the caller's **target** project (`transfer.rs` `resolve_collection` on `grant.project`). No constraint verifies that the target collection belongs to `console`.

A console account can therefore write rows into the console tenant under arbitrary database/collection IDs. Ordinary project keys cannot reach this path: `Grant::authenticate` gives a key `actor=""` (`migrations.rs`), and `resolve_import_file` requires a non-empty actor that matches the console file uploader.

**Impact**

Wrong-tenant write and data pollution of the instance-admin tenant. It is not a cross-tenant read and it does not let a project user write another project, but it breaks the invariant that `project_id` in a write is the authorized project. It becomes a genuine cross-tenant write if `fileProject` ever becomes request-controlled or if another caller reuses `import()`.

**Fix**

- Change `transfer.rs:626` to pass `&grant.project` (or `grant.project.as_str()`) as the write project. Keep `file_project` only for resolving the source bucket/object and for decryption.
- In `transfer.rs:579`, reject `file_project != grant.project` unless the caller is a verified console admin (`grant.key.is_none() && access::admin_mode(...)`); return `general_argument_invalid` otherwise.
- Add a regression test: import an internal console file into a project collection and assert every inserted row has `project_id = grant.project`.

---

### 3.2 Low — Instance-wide health aggregates are readable with a project `health.read` key

**Where**

- `crates/fullboard/worker/src/health.rs:288-293` — `SELECT (SELECT count(*) FROM platform_projects) ..., (SELECT count(*) FROM platform_users) ..., (SELECT count(*) FROM platform_data_records) ..., (SELECT count(*) FROM platform_storage_files WHERE state='ready')` — all tenants.
- `crates/fullboard/worker/src/health.rs:337-345` — sums `sizeActual`, D1 payload and `platform_list_cache` bytes across all projects.
- `crates/fullboard/worker/src/lib.rs:262-269` — `/v1/health/*` (except `version`) requires `Scope::HealthRead`.
- `crates/fullboard/worker/src/project/keys/scopes.rs:101` and `app/config/scopes/project.php:453` — `health.read` is a project-key scope.

**Exploit path**

A project API key created with `health.read` calls `GET /v1/health/usage` or `GET /v1/health/stats` with its own project header. The response contains instance totals: number of projects, users, records and ready files, plus total storage bytes, D1 footprint and cache bytes. No per-tenant detail is returned, but the numbers are cross-tenant.

**Impact**

Aggregate cross-tenant metadata disclosure. It reveals instance size and growth to any project key granted `health.read`, which is normally an operator/console scope. No user, record or file content is exposed.

**Fix**

- Gate `/v1/health/usage` and `/v1/health/stats` behind `console_proof` plus an explicit console-admin check, not a project key scope; or
- Scope the queries to the caller's project (`WHERE project_id = ?1`) and return per-project numbers; or
- Remove `health.read` from the project-key scope catalogue and keep it on the server/console key only.
- Keep `/v1/health` (liveness) and `/v1/health/version` as they are.

---

### 3.3 Low — Upload failure after the R2 put orphans the object

**Where**

- `crates/fullboard/worker/src/storage/files/upload.rs:239` — `object_key = fullboard/files/{mutation_token}`.
- `crates/fullboard/worker/src/storage/files/upload.rs:279` — R2 `put` succeeds.
- `crates/fullboard/worker/src/storage/files/upload.rs:331` — the D1 row is flipped to `ready`.
- `crates/fullboard/worker/src/storage/files/upload.rs:345-354` — `abandon` deletes only the `uploading` D1 row.

**Exploit path**

After a successful R2 put, any failure in the fresh-caller re-check, the `ready` update, or the bucket-settings check calls `abandon()`. The D1 reservation is removed, but the object is neither deleted from R2 nor inserted into `platform_storage_gc`. The scheduled GC (`storage/gc.rs:18-58`) deletes only expired `uploading` **rows** and explicit GC rows, so the orphan is never reclaimed. A client can retry an upload until it hits a failure window (concurrent bucket deletion, role change between checks, transient D1 error) and repeat.

**Impact**

Unbounded R2 storage consumption outside the bucket's `totalSize` accounting and outside the project's quota; cost/availability issue. No cross-tenant read or write.

**Fix**

- In `abandon` (`upload.rs:345-354`), after deleting the reservation, either call `env.bucket("FILES")?.delete(object).await` or insert `platform_storage_gc(object_key, now + grace)` in the same statement/batch. Prefer the GC row so a transient R2 error does not leak.
- Mirror the same compensation in the multipart abort path if it can leave uploaded parts.
- Add an integration test that forces a failure between the put and the `ready` update and asserts either the object is gone or a GC row exists.

---

## 4. Hardening findings

### H1 — `platform_record_batch` is keyed only by an opaque token, with no `project_id`

`migrations/0075_record_create_batches.sql:2-10` creates `platform_record_batch(token, position, id, response, first_sequence, rejection)` with `PRIMARY KEY (token, position)`. Statements in `records/writes/mutations.rs:281,295,308,360` and `records/writes/bulk.rs:339,563` address it by `token` only. `identifiers::mutation_token()` is 128-bit hex (`identifiers.rs:6-8`), so a collision or guess is not realistic, and the token is never returned to a client. The related `platform_record_operator_rows` is also token-only, but its parent `platform_record_operator_runs` carries `project_id` and both `verify` and `publish_rows` check it (`records/writes/mutations/filtered_operators.rs:164,174`).

**Fix:** add `project_id TEXT NOT NULL` to the batch table (new migration), include it in the primary key, and bind it in every batch statement. This is cheap and removes the last tenant-less record scratch table. Add a periodic prune that deletes rows by `expires_at_ms`, not only on the success path.

### H2 — Full-text search assumes the project is `?1`

`database_queries.rs:1365` hardcodes `platform_record_search.project_id = ?1`. This is correct for every current caller: `records()` binds project first (`records.rs:92`), `transactions::staged_source` keeps `?1` (`transactions.rs:386-420`), and bulk mutations use `Catalog::Records`, which has no fulltext indexes, so `compile_search` rejects them. It is fragile: a future source that binds project at another index would search another tenant's terms.

**Fix:** carry a `project_parameter: usize` in `QueryPlan` (initialized from the caller) and build the predicate with `?{project_parameter}`. Add a unit test that a source with project at `?2` searches the right tenant.

### H3 — Manual JSON-path escaping in one module

`records/writes/relations.rs:238` builds `format!("$.\"{}\"", key.replace('"', "\\\""))`. Every other site uses `serde_json::json!` (`schema_writes.rs:1155`, `records/writes/deletes.rs:109,145,333`, `records/writes.rs:1323`), and `records.rs:843` also uses a hand-written quoted path. These are safe because `valid_key`/`valid_id` reject `"`, `\`, `[`, `]` and control characters (`databases.rs:203-216`), but the inconsistency is a trap: if the validator ever admits a backslash, the manual escape is wrong for JSON.

**Fix:** replace the manual construction with `format!("$.{}", serde_json::json!(key))` and centralize all path building in one helper. Add unit tests rejecting `a"b`, `a\\b`, `a[0]`, `a]` and `.`-only segments.

### H4 — VCS webhook fan-out resolves installations across tenants

`vcs.rs:4855-4871` looks up `platform_vcs_installations` by `provider` + `provider_installation_id` with **no** project predicate, and `:4878-4886` falls back to `lower(organization)`. This is deliberate: a GitHub App is account-wide and several projects may install it. Installation creation is receipt- and state-verified (`vcs.rs:1785-1843`), and each resulting job is written to the installation's own `project_id` (`vcs.rs:4919-4960`). The residual risk is that a project which legitimately registers the same installation receives the same events; that is the product behavior, not a bug.

**Fix:** no code change required. Document the invariant and, if the product wants one installation per project, enforce it at registration. Avoid widening the fallback (`organization`) match.

### H5 — Cursor lookups rely on the source's project predicate

`catalog_page.rs:107-123` runs `SELECT json_array(...) FROM ({source}) WHERE cursor_key = ?N` before the page query. The lookup itself has no explicit `project_id`; it is safe only because every `source` carries `project_id = ?1`. The same pattern exists in `alerts.rs` (`cursor_values`, `page_query`), `videos/query.rs` (`entity.base()`), `vcs.rs`, `notifications.rs` and `reviews/query.rs`, all of which do include the project.

**Fix:** add a contract test (or a debug assertion) that every `catalog_page` source contains `project_id` before it is accepted. This is the cheapest way to keep future callers honest.

### H6 — Shape/vector query builder is not wired yet

`database_queries.rs:967` (`shape_sql`) and `:1465` (`vector_distance`) add aggregates, `GROUP BY`, `HAVING`, `DISTINCT` and vector distance. They are currently unused outside the module (`grep` shows no call sites). Alias handling is correct (`valid_alias` + `quote_alias` doubling `"`), and `Field` remains the only source for columns. When wired, the same rule as H5 applies: the `source` must be project-scoped, and shaped rows must not be returned from a cross-tenant source.

**Fix:** when the read path is added, pass the plan's project parameter explicitly and add a test that a shaped query on a two-tenant fixture returns only the caller's rows.

### H7 — Global GC/build tables rely on server-generated keys

`platform_storage_gc`, `platform_storage_parts` and `platform_storage_upload_gc` have no project column; `platform_compute_build_objects` carries `project_id` but its uniqueness key is global `(bucket, object_key)`. They are safe because every key is either a 128-bit `mutation_token()` or a project-prefixed key (`site-deployments/{project}/...`, `worker-deployments/{project}/...`, `compute-output/{project}/...`, `function-execution-inputs/{project}/...`). Keep that invariant: never accept an object key from an HTTP body and store it in these tables.

### H8 — S3 bucket totals are updated in a second batch

`s3.rs:390-407` updates the file row and then, in a separate batch, updates `platform_storage_buckets.totalSize` and enqueues GC for the prior key. A failure between the two leaves `totalSize` drift (cosmetic quota accounting). Not a tenant issue; combine the three statements in one `db.batch` when touching this code.

### H9 — Object keys without a project prefix

Affected families: `_photos/{user_id}/{photo}` and `_photos_teams/{team_id}/{photo}` (`avatars/photo.rs:404-408`), `{video_id}/outputs/...` (`videos/playback.rs:299,605,782`), `fullboard/migrations/{id}` (`migrations/transfer.rs:1384`), `compute-source/{unique}` (`project/compute/uploads.rs:154`, `duplicates.rs:127`, `remote.rs:411`). `identifiers::unique()` is time-prefixed with 7 hex random chars (28 bits), so it is an identifier, not a secret.

**Fix:** prefix with `projects/{project}/` (or a per-project hash) in the key builder. This makes a leaked key non-transferable across tenants and removes reliance on ID entropy. Keep the D1 row lookup as the authorization check regardless.

### H10 — MQTT connection refresh/release by ID only

`mqtt/auth.rs:124,132` update/delete `platform_mqtt_connections` by `id` with no project predicate. The ID is a 128-bit `mutation_token()` generated per socket (`mqtt.rs:107`), never client-supplied. Safe today; add `project_id=?2` for defense-in-depth and to keep the "every tenant write names project_id" invariant.

---

## 5. No issue found

The following areas were checked and found correct:

1. **Value binding.** 1,164 `bind_refs`/`bind` sites; no request value is interpolated into SQL. Search terms, cursor IDs, order attributes, filter values, `IN` lists, JSON payloads and `LIKE` patterns all bind.
2. **Identifier injection.** No table, column, `ORDER BY`, `GROUP BY` or `HAVING` identifier comes from a raw request string; all go through enums, static maps or schema validation.
3. **Schema key injection.** `valid_id`/`valid_key` (≤36, alnum `._-`, first char restricted) gate every attribute/column key that becomes a JSON path. Dots are handled by quoted segments.
4. **FTS / `MATCH`.** `platform_record_search` filters project, database, collection, record and attribute. The other FTS tables return rowids to an outer project-scoped query.
5. **`LIKE` wildcard injection.** The only `LIKE` escapes `%`, `_` and `\` and uses `ESCAPE '\'`.
6. **`IN (...)` construction.** Every caller-controlled list expands from `json_each(?)` or is rendered as individual `?N` placeholders; no string-joined value list reaches SQL.
7. **`json_extract` paths.** Constant, `document_path`-validated, or `json!`-quoted. No path can escape its quoted segment.
8. **Order/cursor/select.** Field maps per catalog; unknown names return 400/501. Cursors are `valid_id`.
9. **Records.** `RECORD_KEY`, `RECORD_SCOPE`, `ADDRESS`, `ENTRY`, `UNIQUE_INDEXES`, cascade scopes and relation junctions all carry `project_id` (plus `database_id`, `collection_id` where relevant).
10. **Transactions.** `selection`/`gate` carry `t.project_id=?1`; `owned()` binds the operation token and owner; staged views join on `(project_id, transaction_id)`.
11. **Catalog writes.** `target`, `parent`, `authorized` and `identity` all use `project_id=?1`; the table name is one of two constants.
12. **Storage.** File, bucket, token and multipart lookups include `project_id` and `bucket_id`; the S3 logical key is resolved to a D1 row scoped by project; R2 keys are server-generated.
13. **Messaging.** Messages, providers, topics, subscribers, targets and delivery plans/recipients join on `project_id`.
14. **VCS/reviews/alerts/videos.** Every read and write names `project_id`; the only cross-tenant query is the webhook fan-out (H4), which writes back per installation.
15. **Console/admin.** `GRANTED` checks membership, role, project `$permissions`, enabled user, MFA and session validity; the routes that bypass `GRANTED` do an explicit membership check. No "console session alone is global admin" path was found.
16. **FTS triggers.** `0103_record_query_operators.sql` insert/update/delete triggers filter `project_id`, `database_id`, `collection_id`; the backfill joins on all three.
17. **Sequence/ownership triggers.** Deployment, database, collection, team, membership, messaging and video sequences are per-project; the webhook fan-out trigger matches `w.project_id = NEW.project_id`.
18. **D1 atomicity.** Record store/update, bulk create/update, catalog create/update/delete, transaction staging/commit and auth token consumption use a single `db.batch` for the row write, the outbox event and the dependent rows. No `BEGIN`/`COMMIT` string SQL and no `exec()` were found.
19. **Error paths.** `fetch()` maps every propagated error to a static `general_server_error` (`lib.rs:72`); query errors return fixed messages (`database_queries.rs:2365-2414`). No SQL text, table name or binding is echoed.
20. **Encryption AAD.** `auth_secrets::associated_data(project, user, purpose, record)` binds the project into the AAD (`auth_secrets.rs:10,26`), so a sealed value moved across tenants fails to open.
21. **Project keys / ephemeral keys.** Key lookup, reveal and ephemeral acceptance all filter `project_id`; ephemeral JWT claims must match the request project (`project/keys/ephemeral.rs:194-220`).
22. **Project transfers.** Claim requires the transfer secret, recipient team sequence, sender team sequence and project metadata sequence (`project/directory/transfers.rs:349-410`).

---

## 6. Top 15 risks

Ranked by practical impact, not by likelihood alone. "Confirmed" means the code behavior is verified; "hardening" means no exploit path was found.

| # | Severity | Risk | Evidence | Status |
|---:|---|---|---|---|
| 1 | Medium | Migration import writes rows under `file_project` (source file tenant) instead of `grant.project` | `migrations/transfer.rs:579,626,789,878` | Confirmed |
| 2 | Medium | R2 keys for avatars, videos, migration exports and compute sources are not project-namespaced; `unique()` is time + 28 random bits | `avatars/photo.rs:404-408`; `videos/playback.rs:299,605,782`; `migrations/transfer.rs:1384`; `project/compute/uploads.rs:154` | Confirmed format; hardening impact |
| 3 | Low | Upload failure after R2 put orphans the object forever; repeatable storage/cost leak | `storage/files/upload.rs:279,331,345-354` | Confirmed |
| 4 | Low | `/v1/health/usage` and `/v1/health/stats` expose instance-wide counts and bytes to any `health.read` project key | `health.rs:288-293,337-345`; `lib.rs:262-269` | Confirmed |
| 5 | Low | `platform_record_batch` has no `project_id`; all statements address it by opaque token | `migrations/0075_record_create_batches.sql:2-10`; `records/writes/mutations.rs:281,295,308,360` | Hardening |
| 6 | Low | VCS webhook fan-out selects installations across tenants by provider installation ID / organization | `vcs.rs:4855-4886` | By design; documented |
| 7 | Hardening | Full-text search hardcodes `?1` as the project parameter | `database_queries.rs:1365` | Correct today |
| 8 | Hardening | Manual JSON-path escaping in relations (and a hand-written path in `records.rs`) vs `json!` elsewhere | `records/writes/relations.rs:238`; `records.rs:843` | Safe via `valid_key` |
| 9 | Hardening | Cursor lookups rely on every `source` carrying `project_id`; no contract test enforces it | `catalog_page.rs:107-123`; `alerts.rs`; `videos/query.rs`; `vcs.rs` | Correct today |
| 10 | Hardening | Admin/console surface depends on `GRANTED` being applied by every route; one new route that calls `console_proof` alone would be cross-tenant | `project.rs:42-72`; call sites in §2.3 | Correct today |
| 11 | Hardening | `document_path` whitelist is the only thing preventing JSON-path breakout; no unit test locks it | `database_queries.rs:404-414` | Correct today |
| 12 | Hardening | Aggregate/`HAVING`/vector query builder is parsed but not wired; aliases are safe only if the read path keeps `quote_alias` and project scoping | `database_queries.rs:967,1465,1503-1513` | Not wired |
| 13 | Hardening | Global GC/build tables (no project column) are safe only while every object key remains server-generated | `storage/gc.rs:18-58`; `compute_builds/objects.rs:22-42` | Invariant |
| 14 | Low | S3 bucket `totalSize` update is a second batch; failure leaves accounting drift | `s3.rs:390-407` | Operational |
| 15 | Hardening | MQTT refresh/release by connection ID only (random 128-bit, not client-supplied) | `mqtt/auth.rs:124,132` | Defense-in-depth |

### What is *not* on the list

- No SQL injection.
- No cross-tenant record read through the records, databases, collections or transaction APIs.
- No console session that can read another tenant's data without team membership; `GRANTED` enforces it.
- No tenant-less write reachable from an HTTP route except the migration import write target (§3.1).
- No SQL echoed in an error response.

---

## 7. Fix checklist

Ordered by value per line changed:

- [ ] `migrations/transfer.rs:626` — write `grant.project`, not `file_project`; assert equality at `:579` for non-console actors.
- [ ] `storage/files/upload.rs:345-354` — delete the R2 object or enqueue `platform_storage_gc` in `abandon`.
- [ ] `health.rs:288-293,337-345` — make stats/usage console-only or project-scoped.
- [ ] `avatars/photo.rs:404-408`, `videos/playback.rs:299,605,782`, `migrations/transfer.rs:1384`, `project/compute/uploads.rs:154` — add a project prefix to every object key.
- [ ] New migration + `records/writes/mutations.rs` / `bulk.rs` — add `project_id` to `platform_record_batch` and bind it in every statement.
- [ ] `database_queries.rs:1365` — take the project parameter from the plan instead of hardcoding `?1`.
- [ ] `records/writes/relations.rs:238` and `records.rs:843` — use `serde_json::json!` for JSON paths.
- [ ] `catalog_page.rs` — add a source contract test that requires `project_id`.
- [ ] `s3.rs:390-407` — one batch for file update, bucket totals and GC.
- [ ] Add unit tests for `valid_key`/`valid_id`/`document_path` rejecting `"`, `'`, `\`, `[`, `]`, `$`, empty segments and overlong names.
- [ ] Add a two-tenant fixture test for each catalog: create the same IDs in two projects, query with project A's credential, assert zero project-B rows and a 404 for B's IDs.

---

## Appendix A — How the counts were produced

1. Extract every Rust string literal (regular and raw), tracking source lines without counting escaped `\n`.
2. Keep literals whose first non-space token is `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `WITH`, `CREATE` or `PRAGMA`; this yields 1,349 statements. The raw extraction (1,712) also captures fragments passed to helper functions and prose that mentions SQL.
3. Extract `{...}` placeholders and classify them as static constants (`GRANTED`, `gate`, `MODEL`, …), parameter indexes (`?{parameter}`), or identifiers.
4. Extract `FROM`/`JOIN`/`INTO`/`UPDATE` targets to build the 205-table inventory.
5. Cross-check every table with `project_id` in `migrations/*.sql` against its statements; inspect every statement that touches a tenant table without naming `project_id`.
6. Inspect every `console_proof(` call site and every `db.batch(` site by hand.

The 11 tables without `project_id` were enumerated by parsing every `CREATE TABLE` body in `migrations/*.sql`; the remaining 137 regular tables either carry `project_id` or are one of the FTS/scratch tables listed above. The five tables that are global by key but still carry a `project_id` column (`platform_outbox`, `platform_webhook_deliveries`, `platform_compute_build_objects`, `platform_storage_files`, `platform_schema_jobs`) were treated as tenant tables in the matrix.

## Appendix B — Main files audited

`lib.rs`, `http.rs`, `access.rs`, `sql` builder (`database_queries.rs`, `catalog_page.rs`, `databases.rs`, `collections.rs`), `records.rs` + `records/**`, `transactions.rs` + `transactions/**`, `catalog_writes.rs` + `catalog_writes/**`, `schema_writes.rs` + `schema_writes/**`, `storage.rs` + `storage/**`, `s3.rs` + `s3/**`, `project.rs` + `project/**`, `account.rs` + `account/**`, `teams.rs` + `teams/**`, `messaging.rs` + `messaging/**`, `vcs.rs`, `reviews.rs` + `reviews/**`, `alerts.rs`, `videos.rs` + `videos/**`, `webhooks.rs` + `webhooks/**`, `migrations.rs` + `migrations/**`, `health.rs`, `usage.rs`, `presences.rs`, `notifications.rs`, `compute_builds.rs` + `compute_builds/**`, `compute_runtime.rs`, `static_sites.rs` + `static_sites/**`, `avatars.rs` + `avatars/**`, `mqtt.rs` + `mqtt/**`, `realtime.rs` + `realtime/**`, `embeddings.rs`, `console.rs` + `console/**`, and all `migrations/*.sql`.

This document was produced without modifying code, configuration, migrations, RFCs or existing documentation. No commit was made.