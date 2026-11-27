# Known limitations — Rust/Cloudflare port

**Status: read-only registry, 2026-11-24.** This document consolidates every
explicit limitation, 501/500 refusal, disabled feature and blocked surface found
in the Rust Worker (`crates/fullboard/worker`) and its supporting audits. It
does not change code, configuration, scenarios, the RFC or any existing
document.

| | |
|---|---|
| Reference commit | `f5ceb0b92ad128b13f81110b85f63d044d426654` |
| Candidate | Branch `work/migration-rust-cloudflare`, HEAD `6b03663938` plus the working tree |
| Primary sources | RFC §2–§3; `final-gaps`, `security-review`, `security-verification`, `sql-safety`, `migration-lint`, `concurrency`, `api-compatibility`, `pagination`, `error-consistency`, `retention`, `data-import`, `console-api-coverage`, `console-ui-coverage`, `console-ui-quality`, `console-feature-gaps`, `operations`, `deployment`, `provisioning`, `realtime-protocol`, `e2e-coverage`, `registry-final` |
| Verification level | Static source reading plus the recorded local proofs and a first seeded A/B campaign (722/2,517 recorded scenarios). No Cloudflare deployment, no console build |
| Rule of precedence | The cited source file wins over any prose, including this table. Several audited documents predate the current tree; see LIM-88 in §9 |

The tree moved while the audits were written. A row below is therefore pinned to
the behaviour of the cited owner file at this snapshot, not to the status word in
an older report. Where an older report is contradicted by source, the
contradiction is recorded in §13 (former gaps now covered) or in LIM-88.

## Legend

| Class | Meaning |
|---|---|
| **S** | Deliberate scope choice: the capability is a non-goal for this delivery, or only a subset is claimed |
| **R** | Runtime or platform constraint: Workers, D1, R2, Durable Objects, Queues, Cron, or a missing native codec/transport |
| **X** | External dependency: the PHP reference, Docker/Bun/Composer, Cloudflare account resources, credentials, or a third-party service |
| **P** | Accepted parity debt: a client-visible deviation that is not blocked by the platform, but is not yet fixed |
| **C** | Cloud-only surface: no route exists in this repository's PHP reference, so it cannot be ported from this source |

A row may name two classes when the cause is truly mixed; the first is the
dominant one. “Proof” means either a registered scenario, a local proof fixture,
or a static audit section with no runtime execution.

## Summary

| Section | Rows | S | R | X | P |
|---|---:|---:|---:|---:|---:|
| 1. Storage and media | 10 | 5 | 4 | 1 | 0 |
| 2. Identity, mail and directory | 8 | 4 | 3 | 1 | 0 |
| 3. Messaging, realtime and MQTT | 11 | 7 | 1 | 1 | 2 |
| 4. Databases and query surface | 14 | 4 | 0 | 0 | 10 |
| 5. Compute, VCS and deployments | 10 | 6 | 2 | 1 | 1 |
| 6. Reviews, advisor and background products | 8 | 7 | 0 | 1 | 0 |
| 7. Migrations, import and retention | 14 | 9 | 4 | 1 | 0 |
| 8. Console | 3 | 2 | 0 | 1 | 0 |
| 9. Delivery, parity and verification | 10 | 1 | 0 | 9 | 0 |
| **Product/runtime subtotal** | **88** | **45** | **14** | **16** | **13** |
| 10. Cloud-only surfaces | 15 | 15 | 0 | 0 | 0 |
| **Total** | **103** | **60** | **14** | **16** | **13** |

Mixed-cause rows are assigned to their dominant class (the first in the cell).
The Cloud-only table is counted separately from the 88 product/runtime rows
because those surfaces are not port defects: their PHP reference does not exist.
Many product rows are also named in `final-gaps`; the rest consolidate findings
from the topic audits. The source file remains authoritative when the counts
drift.

---

## 1. Storage and media

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-01 | Bucket compression `zstd` | Upload returns **501 `general_service_unsupported`** (`File compression zstd has not been ported; use none or gzip`). A stored zstd object is also refused on download and preview. `gzip` and `none` work, including the 20 MB threshold. | **R** — no zstd codec in the Worker build | `storage/files/upload.rs:69-82`; `storage/files/compression.rs:1-10`; `storage/files/delivery.rs:45-50`; `storage/files/preview.rs:82-88` | `fixtures/storage-compression-proof.mjs`; `scenarios/storage-compression.json` (candidate-only) |
| LIM-02 | Bucket antivirus | Upload returns **501 `general_service_unsupported`** when `APP_STORAGE_ANTIVIRUS=enabled` and the bucket policy has `antivirus=true`. S3 PUT returns **400 `InvalidRequest`** (`S3 writes require a bucket with antivirus disabled`). `/v1/health/anti-virus` returns **500 `general_server_error`** when enabled. No scan exists. | **R** — no antivirus service | `storage/files/upload.rs:75-80`; `s3.rs:1639-1645`; `health.rs:321-328` | `fixtures/storage-upload-policy-proof.mjs`; `fixtures/health-proof.mjs`; RFC line 39 |
| LIM-03 | Single-request and multipart upload | A single request is capped at **20,000,000 bytes**; a larger body returns **501** (`This upload requires the multipart implementation`). Multipart then refuses SVG sanitization, image metadata stripping, and image `stripMetadata` with **501**. | **R** — multipart parts are stored before assembly, so a whole-file sanitizer cannot run | `storage/files/upload.rs:26,52,69-72,165-199` | `fixtures/storage-upload-policy-proof.mjs` |
| LIM-04 | Metadata stripping codecs | `stripMetadata` on TIFF, HEIC and AVIF returns **501** (`Metadata removal ... has not been ported; upload with stripMetadata disabled`). JPEG, PNG, GIF and WebP metadata is rewritten without re-encoding pixels. | **R** — no TIFF/HEIF metadata rewriter | `storage/files/upload.rs:189-199,508-521` | `fixtures/storage-upload-policy-proof.mjs` |
| LIM-05 | S3 gateway subset | Multipart create/part/complete/abort/list, folder markers, and unmodelled S3 subresources return **501 `NotImplemented`**. Single PUT/GET/HEAD/DELETE, bucket operations, bulk delete and a simple server-side copy work. | **S** — only the Appwrite-compatible S3 subset is in scope | `s3.rs:136-137,923-940,1277-1323,1487,1527` | `fixtures/s3-gateway-proof.mjs`; final-gaps B12 |
| LIM-06 | Video thumbnails | A `width`/`height` request returns **501 `general_service_unsupported`** (`Thumbnail resizing has not been ported`). An `output` format different from the stored one also returns **501**. The imported thumbnail can be served as stored. | **S** — no transform pipeline for video thumbnails | `videos/playback.rs:236-252` | `fixtures/videos-api-proof.mjs` |
| LIM-07 | Video transcoder | Renditions stay `pending`; no encoder job or consumer exists. Metadata, playback, captions and segments routes work on imported artifacts. | **S** — transcoding is out of scope | `videos/api.rs`; no `workers/` consumer | final-gaps B6; `docs/architecture.md` §3.4 |
| LIM-08 | Avatar screenshots | Without `_APP_BROWSER_HOST`, returns **404 `avatar_remote_url_failed`** (`no browser service is configured`). `output=heic` returns **501** (no HEVC encoder). The browser service is a separate deployment and owns its own egress policy. | **X** — capture service not deployed; no HEVC encoder | `avatars/generated.rs:713-775,814-840` | `fixtures/avatars-proof.mjs`; security finding 4 |
| LIM-09 | Deployment screenshots | No capture, retry or clearing job exists. Deployment screenshot fields are preserved exactly as imported. | **S** — no screenshot service is invented | `workers/mod.rs:20-23` | final-gaps B17; `docs/e2e-coverage.md` |
| LIM-10 | Deployment retention | `retention.rs` `logs` deletes **failed/canceled** deployments older than 30 days when they are neither the active nor the latest deployment of the resource and no build intent holds a lease. Ready deployments are never pruned, and there is no per-resource or per-plan retention policy. | **S** — only a global terminal sweep | `retention.rs` (`SQL_DEPLOYMENTS`); `workers/maintenance.rs` | `docs/retention.md`; migration-lint §7 |
| LIM-89 | SVG upload content (owner decision 4) | An `.svg` upload (or SVG-sniffed content) goes through `sanitize_svg()`: scripts, event handlers, external references and DTD/entity declarations are removed or the upload is refused with **400 `storage_invalid_file`** (a `<!DOCTYPE … [<!ENTITY …>]>` document). The reference stores SVG bytes as uploaded, so `signature`, `sizeOriginal` and `sizeActual` differ for an SVG it would keep verbatim, and a DOCTYPE SVG it answers **201** is refused here. A corrupted image whose metadata cannot be stripped is now **kept unchanged and answered 201**, like the reference (`Buckets/Files/Create.php::stripMetadata()` catches the exiftool failure and returns `null`). | **S** — deliberate security divergence decided 2026-11-27 (`docs/product-decisions.md` #4): stored-XSS protection stays; corrupted-image handling is aligned | `storage/files/upload.rs` (`sanitize_svg`, `strip_metadata` call site) | `fixtures/storage-upload-policy-proof.mjs` (`svg_*`, `unsafe_xml_rejected`, `invalid_image_kept_unchanged`); `scenarios/storage-upload-policy.json` (`storage_upload_policy_svg_sanitized`, `_svg_safe`, `_svg_doctype` stay A/B differences by decision; `_invalid_png` expects the reference 201) |

---

## 2. Identity, mail and directory

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-11 | LDAP sign-in and test | Sign-in returns **501 `general_service_unsupported`** when hosts/baseDn are configured, and **501 `user_auth_method_unsupported`** when they are not; it never attempts a bind. `POST /v1/project/ldap/tests` returns **501 `general_service_unsupported`**. | **R** — the Worker runtime has no LDAP transport | `account/ldap.rs:33-45`; `project/ldap.rs:338-349` | No LDAP scenario (final-gaps D4); static source |
| LIM-12 | Project SMTP delivery and test | Project `smtp` settings are stored but never read for delivery. Every transactional message is built from `AUTH_EMAIL_FROM` and sent through the `AUTH_EMAIL` binding. `POST /v1/project/smtp/tests` returns **501** (`requires an SMTP transport`). Canonical account/MFA/team mail therefore ignores a configured SMTP server. | **R** — no raw TCP/SMTP client; the platform transport is `AUTH_EMAIL` | `email.rs:9-43`; `project/smtp.rs:282-297` | final-gaps A2; no SMTP proof |
| LIM-13 | Central mail queue | There is no durable central mail queue. Each producer keeps its own D1 state (`platform_account_tokens.delivery_state`, `platform_mfa_challenges.delivery_state`, `platform_team_invite_mail.state`). A `sending` row that goes silent becomes `uncertain` and is never resent automatically. The `mail.backlog` task only counts the backlog. | **S** — no central queue is invented | `workers/mail.rs:1-45` | `docs/deployment.md` §7; RFC §2 |
| LIM-14 | Phone OTP delivery | Without `_APP_SMS_PROVIDER`, phone routes return **503 `general_phone_disabled`**. With the variable set, the route is enabled but no SMS is sent; the code is generated locally and only mock numbers have a known code. | **S** — SMS is not delivered by this deployment | `account/phone.rs:139-141,245-267,591-596` | final-gaps B15; RFC line 132 |
| LIM-15 | Breached-password check | With `_APP_PWNED_PASSWORDS_DSN` set to a real service, every password check returns **503 `general_pwned_passwords_unavailable`**. With no DSN, the result is `false` (not breached). No breach lookup runs. | **X** — no breached-password service client | `account/policy.rs:166-176,193-198` | RFC line 116; static source |
| LIM-16 | MFA authenticator administration | `DELETE /v1/users/:userId/mfa/authenticators/:type` accepts **only `totp`**; any other type returns **400 `general_argument_invalid`**. A Console Security view now lists and revokes passkeys and reads/rotates MFA recovery codes, but the API has no admin passkey-create route and email/phone authenticators still cannot be removed. | **S** — the remaining factor types are out of scope on this route | `account/users/mfa.rs:62-63`; `apps/console/src/components/pages/projects/$projectId/auth/users/Security.tsx` | `docs/console-feature-gaps.md` §1, §7 items 1, 7 |
| LIM-17 | Project transfer expiry | `platform_project_transfers` stores a sealed secret and an expiry. `retention.rs` `delivery` deletes rows past `expires_at_ms` with a one-day grace, in bounded batches, on the Cron matrix. A claim still rejects an expired row before the sweep runs. | **S** — expiry is enforced and swept | `project/directory/transfers.rs`; `retention.rs` (`SQL_TRANSFERS`) | `docs/data-model.md` §3.2; migration-lint M-16 |
| LIM-18 | Password policy breadth | Password history, dictionary, personal-data, rotation and revocation policy are applied; compromised-password detection is not (LIM-15), and legacy hash profiles above the Worker verification cap cannot log in (api-compatibility R19). | **R** — CPU cap and missing breach service | `account/password.rs`; `account/policy.rs` | `docs/api-compatibility.md` R19 |
| LIM-90 | SMTP host on a private or loopback address (owner decision 5) | Messaging SMTP providers (`POST`/`PATCH /v1/messaging/providers/smtp`) and the project SMTP settings refuse a literal private, loopback, link-local or reserved address and `localhost` names with **400 `general_argument_invalid`**. The reference accepts them (`messaging-providers.json` `messaging_provider_smtp_private_literal`: reference 200, candidate 400). | **S/R** — kept on purpose (`docs/product-decisions.md` #5): a Worker cannot reach a private host, and the refusal closes an SSRF path | `project/smtp.rs` (`valid_host`, `public`); `messaging/providers.rs` (`smtp::validate`) | `scenarios/messaging-providers.json` (A/B difference by decision) |

---

## 3. Messaging, realtime and MQTT

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-19 | Message network delivery | The planner resolves recipients and publishes MQTT only. No dispatch path sends email, SMS or APNs. A plan whose recipients are not all native MQTT waits for its adapters and never reaches network delivery. Provider test adapters exist for Resend, Mailgun, SendGrid, Twilio and mock; other providers return **501 `general_not_implemented`** on the test route. | **S** — only the native MQTT broker is wired to dispatch | `messaging/dispatch/mqtt.rs`; `messaging/providers/delivery.rs:55-60`; `messaging/providers.rs:237-239` | `fixtures/messaging-dispatch-proof.mjs`; final-gaps B16 |
| LIM-20 | Console live tail | Every `console.tail` or `console.tail.*` subscription returns WebSocket **1008 policy violation** (`Console live tail is only available on an authorized console connection`). No tail authorization, rate limit or revocation exists. | **S** — tail registry not ported | `realtime/protocol.rs:96-98` | realtime-protocol RT-05; final-gaps B8 |
| LIM-21 | Realtime event families | Eight event prefixes are delivered (`users`, `teams`, `presences`, `documents`, `rows`, `files`, plus legacy/typed database variants). Console/admin subscriptions never receive `projects`, `executions`, `deployments`, `schema`, `reports`, `videos`, `rules`, `migrations` or `monitors`. | **S** — only data-plane event families are wired | `realtime.rs`; `realtime/delivery.rs` | realtime-protocol RT-04; RFC line 259 |
| LIM-22 | Realtime limits | Frame cap is **512,000 bytes** (reference 64,000), message rate **120/min** (reference 32/min when abuse is enabled), connections **2,048 per project Durable Object** (reference ~1,200 per worker). There is **no per-IP connection-attempt limit** (reference 128/min). Subscriptions/channels/queries caps of 100 match. | **S** — limits are pinned by the candidate proof; per-DO counting is deliberate | `realtime.rs:30-31,291,361-386`; `realtime/protocol.rs:73-80` | realtime-protocol RT-10/RT-11, D-1; `realtime-admin-proof.md` |
| LIM-23 | Realtime delivery semantics | The candidate closes a socket **before** delivering the event that revoked access (reference delivers then closes); re-subscribing to an existing `subscriptionId` resets `from = latest` and can skip queued events; backlog drain is about **20 events/s/project**; a create/update can be dropped when the row is deleted or recreated before delivery. | **P** — delivery ordering and cursor semantics are not yet matched | `realtime.rs`; `realtime/delivery.rs`; `realtime/protocol.rs` | realtime-protocol RT-01/RT-02/RT-03/RT-07 |
| LIM-24 | MQTT 3.1.1 authentication | Protocol level 4 is parsed but the username/password fields are ignored, so every stock MQTT 3.1.1 client receives **CONNACK 5** (not authorized). Only MQTT 5 enhanced authentication (`appwrite-session`, `appwrite-jwt`) works. | **S** — level 4 auth is not implemented; the reference is also nominal here | `mqtt/packet.rs:176`; `mqtt.rs:409` | realtime-protocol MQ-01 |
| LIM-25 | MQTT inbound publish and QoS 2 | Inbound `PUBLISH` is validated and discarded; no `PUBACK`, `PUBREC`, `PUBREL` or `PUBCOMP` is sent, and nothing is routed. QoS 2 is not implemented; the broker grants at most QoS 1. | **S** — the broker is push-only | `mqtt.rs:377-381`; `mqtt/packet.rs:300-315` | realtime-protocol MQ-02/MQ-04; `messaging-dispatch-proof.mjs` |
| LIM-26 | MQTT session semantics | Will messages are parsed but never published; retained messages are neither stored nor delivered; client-id takeover and `Session Expiry Interval` are not implemented. Reconnect grace is **45 s** (reference 30 s). | **S** — non-retained, no-will broker semantics | `mqtt.rs:28,387-444`; `mqtt/packet.rs:418-429` | realtime-protocol MQ-05/MQ-06/MQ-07/MQ-18 |
| LIM-27 | MQTT delivery latency | Live delivery polls the journal every **3 seconds**; session revocation is observed on the next poll, so idle connections can outlive a deleted session by up to ~30 s and subscribed ones by ~3 s. The reference pushes from pub/sub immediately. | **R** — Durable Object alarm polling | `mqtt.rs:113-114,190-197` | realtime-protocol MQ-08/MQ-09 |
| LIM-28 | MQTT over TCP | `#[event(connect)]` has no production ingress. TLS 8883 needs Spectrum or an equivalent TCP proxy; only MQTT over WebSocket (`/v1/mqtt`) works through the normal fetch route. | **X** — Cloudflare ingress resource not provisioned | `lib.rs:65-68`; `mqtt/tcp.rs:19-35`; `wrangler.toml` | `docs/deployment.md` §1 |
| LIM-29 | Realtime admin credentials | `mode=admin` accepts a standard project key with any read scope and then grants all project read roles to the viewer; `team:` audiences are not covered. This is broader than the key's REST authority. | **P** — scope narrowing is not implemented | `realtime.rs:982-1009,701-713` | realtime-protocol RT-06; security review |

---

## 4. Databases and query surface

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-30 | Unsupported filter methods | `Query.regex`, `Query.orderRandom` and every join method (`join`, `innerJoin`, `leftJoin`, `rightJoin`, `fullOuterJoin`, `crossJoin`, `naturalJoin`) return **501 `general_query_unsupported`**. | **P** — these methods are not translated to SQLite | `database_queries.rs:1140-1170` | final-gaps B10; `database-query-operators-proof.mjs` |
| LIM-31 | Aggregate, distinct and vector edge cases | Base aggregates (`count`, `sum`, `avg`, `min`, `max`), `groupBy`, `having`, `distinct` and vector distance work on record lists. A **cursor** with any shaped read returns **501**; **relationship expansion** with a shaped read returns **501**; aggregates/distinct over an **encrypted attribute** return **501**. | **P** — list shaping is implemented; the combinations are not | `records.rs:396-427`; `database_queries.rs:903-1000` | RFC spatial/aggregate batches; B10 blanket claim is stale |
| LIM-32 | Search edges | Top-level `search` works on databases, collections, tables, buckets and files (pagination P-09 is stale for those) and query-level search works on identities. `GET /v1/users/identities?search=` remains **501** because `Catalog::Identities` is not in the top-level whitelist. `search` over a **pending transaction view** returns **501 `general_query_unsupported`** because staged rows are not in the FTS table. A record search without a declared full-text index returns the reference **400**. | **P** — two search paths are still not exposed; staged rows are not indexed | `database_queries.rs:585-605,1163-1195,1727-1739`; `records.rs:359-370` | pagination P-09; RFC transaction reads; §13 |
| LIM-33 | Attribute and index ordering | Ordering attributes or indexes by `$sequence`, and filtering indexes by `attributes`, returns **501 `general_query_unsupported`**. | **P** — schema catalog does not map those fields | `database_queries.rs:118,265` | pagination P-20 |
| LIM-34 | List limit above 5000 | Any `catalog_page` list with `limit > 5000` returns **501** (`This catalog query method has not been ported to D1`) instead of the reference value error **400**. | **P** — a product cap is reported as a port gap | `database_queries.rs:617-621`; `catalog_page.rs:199-201` | pagination P-17 |
| LIM-35 | Nested relationship depth | Immediate creates/upserts descend two levels. Deeper recursion, deeper deferred paths, nested relationship documents inside a relationship value, and some grouped relationship writes return **501**. | **S** — two levels are the claimed contract | `records/schema.rs:563`; `records/writes/nested.rs:43`; `records/writes.rs:1685` | `database-nested-relationships-depth-proof.sql`; RFC lines 234-238 |
| LIM-36 | Writes during attribute provisioning | Writing an attribute whose schema status is not `available` returns **501** (`Writes during attribute provisioning have not been ported`). | **S** — asynchronous attribute provisioning is not implemented | `records/schema.rs:392-395` | RFC line 144 |
| LIM-37 | Encrypted attributes with operators | Deferred, bulk and upsert writes that combine an **operator** with an **encrypted attribute** return **501** (`Encrypted attributes are not supported on this write path`). Plain encrypted values and deferred encryption batches do work. | **S** — commit evaluates the operator against a stored envelope and cannot seal supplied plaintext | `records/writes/staged.rs:25`; `bulk.rs:207`; `upsert.rs:106` | `database-transaction-encryption-proof.sql` |
| LIM-38 | GraphQL fields with no REST handler | Fields whose REST handler is missing resolve to a **404 or GraphQL error**. The RFC records **46** such fields at its snapshot. GraphQL otherwise preserves the `data` and `path` clusters, 204/binary responses and FCM `serviceAccountJSON`. | **S** — GraphQL only exposes the implemented REST surface | `graphql.rs:31`; schema metadata | RFC line 37; final-gaps B9; `graphql-proof.md` |
| LIM-39 | Legacy API response formats | `X-Appwrite-Response-Format` is applied on only six sites (project settings and compute variables). 32 of 44 versioned models keep the 2.7.2 shape for older SDKs (renames such as `functionId`→`resourceId`, `jwt`→`secret`, removals as extra fields). Request filters `V16`–`V27` are mostly absent; the SDK generator still pins `1.8.0`. | **P** — response/request shapers are not centralised | `project/model.rs:48-101`; `docs/api-compatibility.md` R1-R4, R6-R20 | api-compatibility R1-R20; `docs/api-mapping.md` |
| LIM-40 | Pagination contract | The PHP server-SDK cursor document is rejected; a missing cursor returns **404** instead of **400** in nine sites; schedules/transfers drop filters, cursor and non-createdAt order; video profiles lose search/cursor/default limit; seven totals are not capped; cursor/offset is rejected by notifications and webhooks; ordered attributes are not index-backed. | **P** — pages are implemented, but the contract differs on these edges | `catalog_page.rs`; `project/directory/schedules.rs`; `project/directory/transfers.rs`; `project/videos.rs` | pagination P-01…P-21 |
| LIM-41 | Error and status contract | Any non-empty `Authorization` header returns **501 `user_auth_method_unsupported`** (F-01). `mode=admin` on a route using `access::require` returns **501** (F-02/R5). 32 sites emit unknown **409 `general_conflict`**. Nine cursor sites emit **404** where the reference says **400**. `storage_invalid_file` is **400** instead of **403**. 501 vocabulary uses unknown `general_query_unsupported` / `general_service_unsupported`. `general_service_unavailable` is **501 on some routes and 503 on others**. 31 sites leak internal detail on **500**. `X-RateLimit-Limit` is missing on **429**. S3 contention returns **500 `InternalError`** instead of **503 `SlowDown`**. | **P** — error mapping was not normalised to the reference catalogue | `access.rs:340-350,519-520`; `project/smtp.rs:145`; `notifications.rs:149-153`; `storage/files/upload.rs:440`; `s3.rs` | error-consistency F-01…F-21; final-gaps B21 |
| LIM-42 | Account and organization API keys | `account_…` and `organization_…` key types return **501**. Their scope catalogs are absent; organization keys cannot create or grant project keys. Accepted types are `standard`, `ephemeral`, `dynamic` and unprefixed. | **P** — two key types and their catalogs are not implemented | `access.rs:506-520`; `project/keys/scopes.rs` | api-compatibility R13 |
| LIM-43 | PDO-era input shapes | Pre-1.5 query-string syntax, `<1.9.2` policy/email-template fields, webhook write fields, legacy relationship-update aliases and `X-Appwrite-Reason` are not parsed or persisted. The two relationship-update aliases return **404**. | **P** — legacy request shapers are mostly absent | `access.rs`; `webhooks.rs`; `project/policies.rs` | api-compatibility R4, R9, R10, R11, R14, R18 |
| LIM-87 | DocumentsDB `$sequence` queries | A DocumentsDB document answers a UUIDv7 `$sequence` like the reference (2026-11-27, `databases.rs` `Family::sequence_text`); the integer behind it stays the internal order and cursor key. A query that **filters on `$sequence`** with a UUID value is still read as an integer comparison and matches nothing (or is refused as invalid); ordering by `$sequence` follows creation order, as the reference's time-ordered UUIDs do except within one millisecond. | **P** — the filter keeps the integer column | `database_queries.rs:134`; `records.rs` | `database-reference-alignment-proof.mjs`; `typed-records.json` |

---

## 5. Compute, VCS and deployments

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-44 | Dynamic Workers dependency | Functions and Sites execution requires the `worker_loaders` beta and a compatible published Worker bundle. With no compatible bundle the route returns **501 `general_service_unavailable`**. Without the beta binding, invocation fails; the deployment audit records 501 for every deployment. | **R** — beta feature and account allowlist | `compute_runtime.rs:245-250,365`; `wrangler.toml:60-61` | `docs/deployment.md` §8; final-gaps D7 |
| LIM-45 | Runtime and build compatibility | Native builds accept pre-bundled Node ESM and a conforming Worker descriptor. Shell commands, unbundled dependencies, historical Linux runtimes, build logs and arbitrary system binaries are not supported; such a runtime remains blocked until an equivalent Workers implementation exists. | **R** — no Linux/Docker executor in the target | `compute_builds.rs`; `compute_builds/artifacts.rs` | RFC line 84; RFC line 392; deployment §1 |
| LIM-46 | VCS webhook jobs | `platform_vcs_jobs` is inserted by the GitHub/GitLab/Gitea/Bitbucket webhook handler and drained by `vcs::jobs::scheduled()`: a bounded batch is claimed with a lease, `webhook`/`installation` jobs are marked `done`, `build` jobs retry with backoff and expire to `failed` after 10 attempts or 7 days (`No compute consumer is configured for VCS builds`), and `retention.rs` deletes terminal rows after 7 days. The consumer's only caller is the webhook handler, not the Cron matrix, so progress stops without further VCS traffic, and a push still creates **no deployment**. | **S** — no build consumer; the queue is webhook-driven | `vcs/jobs.rs` (`scheduled`, `process_jobs`, `prune`); `retention.rs` (`SQL_VCS_JOBS`); `fixtures/vcs-proof.mjs` | migration-lint M-08; `fixtures/vcs-proof.mjs` exercises consumption and pruning |
| LIM-47 | Non-GitHub provider archives | GitHub, GitLab, Gitea, Bitbucket, Entire and Origin are parsed. Entire and Origin return **500 `general_server_error`** (`getRepositoryPresignedUrl() is not supported`). A GitLab or Gitea deployment without its endpoint variable returns **500** (`provider is not configured`). GitLab repository listing also filters after the provider page cut (pagination P-10). | **S/X** — provider adapters are partial and need external endpoints | `compute/remote.rs:42-116,255-304` | `docs/deployment.md` §11.8; pagination P-10 |
| LIM-48 | Template deployment into a connected repository | Returns **501 `general_service_unavailable`** (`Template deployments into a connected repository require the open-runtimes jobs service`) when `providerRepositoryId` is set. | **X** — the open-runtimes jobs service is absent | `compute/remote.rs:189-194` | `docs/console-ui-coverage.md` §4.2; final-gaps D4 |
| LIM-49 | Git deployment rebuild | Duplicating a deployment whose previous document carries `providerRepositoryOwner`/`Name` returns **501 `general_service_unavailable`** (`Git deployment rebuilds require a compatible repository binding`). | **S** — no repository binding for a rebuild | `compute/duplicates.rs:66-75` | final-gaps D4; `deployment-duplicates.json` |
| LIM-50 | Disconnecting an imported VCS repository | `PATCH /v1/functions/:id` or `/v1/sites/:id` that clears a previously set repository returns **501 `general_not_implemented`** (`Disconnecting an imported VCS repository is unavailable`). | **S** — the disconnect path is not implemented | `project/compute/mutations/fields.rs:300-315` | final-gaps D4 |
| LIM-51 | Legacy template builds | Creating a resource with `templateRepository`, `templateOwner`, `templateRootDirectory` or `templateVersion` returns **501 `general_not_implemented`** (`Legacy template builds are unavailable`). | **S** — legacy template build path dropped | `project/compute/mutations/fields.rs:207-213` | final-gaps D4 |
| LIM-52 | Signed jobs event is a no-op | `POST /v1/jobs/event` verifies the HMAC and returns **204** but does not enqueue or apply a build result, because the build pipeline is native. A deployment created from a connected repo therefore never receives a remote build result. | **S** — jobs-service callbacks are not modelled | `project/compute/jobs.rs:10-38` | final-gaps B20; `docs/console-ui-coverage.md` §5 row 5 |
| LIM-53 | Build log and command parity | Build logs, output byte layout and build-command compatibility differ from historical Linux builds. Only the Worker artifact and static-site layout are reproduced; this is a verification gap, not a route gap. | **P** — outputs are structurally different by design | `compute_builds/output.rs`; `compute_builds/artifacts.rs` | RFC lines 84-94; final-gaps D4 |

---

## 6. Reviews, advisor and background products

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-54 | Code review service | The review API reads and writes repository/review rows, but nothing runs, resumes or completes an analysis. `POST /v1/reviews/repositories/:id/tokens` returns **501 `general_service_unsupported`** (no GitHub App client). `POST …/usage` returns **404 `review_chat_not_found`** because no webhook queues a chat. | **S/X** — the Hansi review service and GitHub App are absent | `reviews.rs:1-12,103-122`; `reviews/repository.rs:344-392` | final-gaps B14; data-import §2 (`reviews-sql`) |
| LIM-55 | Review chats | `reviewChats` has no table and no importer; a comment that would queue an answer is never stored. | **S** — review-chat model not ported | `services.rs` (no review-chat writer); `main.rs` importer table | final-gaps B2; data-import §6.4 |
| LIM-56 | Advisor reports | Reports and insights are import-only. The API lists, reads and deletes them and reads insights; nothing produces an analysis. The Console `/projects/:id/advisor` page is a `ComingSoonView` placeholder with a disabled sidebar item. No `/v1/agent/**` route exists. | **S** — advisor analysis and Cloud agent are out of scope | `reviews/report.rs:1-6`; `console-ui-coverage.md` §4.5 | console-ui-coverage row 13; final-gaps Cloud table |
| LIM-57 | Monitors | Monitor create/update/delete routes exist, and `alerts/evaluate.rs` implements a real evaluator: it claims due monitors, reads `platform_monitor_usage_metrics` for usage monitors, runs HTTP/TCP/DNS/SMTP probes for probe monitors, writes `platform_monitor_probe_signals`, and applies the threshold transitions. It is **not called from the Cron matrix**, and no writer produces `platform_monitor_usage_metrics`, so usage monitors never fire and probe monitors only run if another caller invokes the evaluator. | **S** — evaluator is implemented but not scheduled; usage source has no producer | `alerts/evaluate.rs`; `alerts.rs` (`pub use evaluate`); no `events.rs` caller; no `INSERT` into `platform_monitor_usage_metrics` | final-gaps B4; migration-lint M-17/M-18 |
| LIM-58 | Console notifications | `notifications/producer.rs` materialises `platform_notifications` from `platform_outbox` rows and `platform_monitor_alerts` for the project's confirmed console members. It is incremental and bounded (cursor in `platform_worker_jobs`, one batch per call) but **drained lazily** from the notification list route, not Cron; a deployment no one lists keeps its notices unproduced until the next list call. Only display-safe fields are copied. | **S** — lazy producer, not a background worker | `notifications/producer.rs`; `notifications.rs` (`producer::drain` in `list`); data-import §2 | final-gaps B3; `fixtures/notifications-producer-proof.mjs` |
| LIM-59 | Usage events and charts | `platform_usage_events` is read and expired (180 days) but never produced by the Worker; `usage-sql` can import history. Only resource gauges are written at runtime. Usage charts for metrics with no local source render an empty series rather than an error, so ClickHouse-only metrics look like zero usage. | **S** — the request-metrics pipeline is absent | `workers/stats.rs:1-26`; `usage.rs:1008-1052`; data-import §2 | final-gaps B7; console-ui-coverage row 10 |
| LIM-60 | Residual abuse limits | The shared write counter paces database/table/document/vector writes (120/min create-update, 60/min delete), storage and token writes (60/min) and team invitations. **22** review (11), proxy (4), usage (2), organization (2), console (2) and advisor (1) declarations have no counter. | **S** — lower-volume routes were not wired to the limiter | `access.rs:464-506` | final-gaps A4 |
| LIM-60A | Outbound DNS pinning and screenshot egress | Webhook, avatar and migration-report destinations are validated syntactically and reject literal private IPs, but no hostname is resolved or pinned. A public name whose DNS answer becomes loopback/RFC1918/link-local at connect time passes validation. The avatar screenshot path additionally depends on an external browser service whose subresource fetches and second DNS resolution the Worker cannot inspect; `allowRedirects:false` is advisory. Migration-provider access is dormant because reports return 501. | **X** — DNS resolution happens inside `fetch`/the browser service | `webhooks/url.rs:44-84`; `avatars/generated.rs:765-834,867-917,975-993`; `migrations/providers.rs:336-388` | security-verification findings 4, 10; security-review finding 10 |

---

## 7. Migrations, import and retention

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-61 | External migration providers | Provider **report** routes return **501 `general_service_unsupported`** (`outbound network access to provider APIs is disabled`). Provider **import** creation returns **202** but the job is immediately marked failed with `PROVIDER_UNAVAILABLE`; no source is read. JSON and CSV transfers work. Provider credentials are still read from GET query strings on the report routes. | **S/X** — provider outbound is disabled | `migrations/providers.rs:180-295`; `migrations/transfer.rs:307-316` | `migrations-api-proof.mjs`; security finding 18 |
| LIM-62 | Import input format | Importers read a JSONL dump of the reference **collections**, not the public migration API payload. The public JSON export destination supports rows only, so it cannot be the source either. A cutover must produce the collection-dump shape. | **S** — importer contract is internal | `main.rs:1364`; `src/projects.rs`; `src/users.rs` | data-import §1 |
| LIM-62A | Migration execution is Cron-driven | Import and export requests create a job and return; progress advances only when the scheduled handler claims the next batch. A job that reaches 20 attempts is failed, and there is no completion webhook: the client polls the job. If Cron is paused, the job waits. | **R** — asynchronous job execution on the Cron trigger | `migrations.rs:47-90`; `migrations/jobs.rs` | `migrations-replay-proof.mjs`; `migrations-api-proof.mjs`; RFC §2 |
| LIM-63 | Object and review-chat import | `avatars-objects` and `videos-objects` are now registered and prepare the R2 manifests (SHA-256, key, MIME, coverage). They have **no `-local` twin**: nothing uploads the manifest, so the operator must PUT it before the row is useful. `reviewChats` still has no table or importer. | **S** — metadata and manifests are covered; the upload applier and review chats are not | `main.rs` (`avatars-objects`, `videos-objects`); `storage.rs` (`avatars_objects`, `videos_objects`); [`media-import.md`](media-import.md) | data-import §6.2-§6.4; `fixtures/media-objects-proof.mjs` |
| LIM-64 | D1 recovery | No down migrations; a bad schema change needs a forward fix. Time Travel is **whole-database** and limited to **30 days**; there is no per-tenant restore or per-tenant time travel. | **R** — D1 platform behaviour | `wrangler.toml`; `docs/operations.md` §3.5, §3.6 | operations §3.6, §12.5 |
| LIM-65 | Single-database ceiling | One D1 database holds every tenant, record, file row, outbox event, list-cache page, site log and execution. The hard ceiling is **10 GB**, not increasable; the practical record ceiling is roughly 2.2 million rows at the current row overhead. | **R** — D1 hard limit and single-writer design | `wrangler.toml:34-38`; schema | capacity §1.4, §2.4; migration-lint risk 10 |
| LIM-66 | Outbox and audit retention | `retention.rs` sweeps the outbox every minute in batches of 500: event rows keep a 7-day realtime resume window, dispatched audit rows 14 days, and console audit rows 180 days. The audit windows are a bounded journal, not an audit store: above roughly 720,000 retained rows/day the 7-day window cannot keep up, and project deletion still erases the only audit trail. | **S/R** — bounded sweep, no dedicated audit store | `retention.rs` `outbox`; `workers/maintenance.rs`; `platform_outbox` | migration-lint §7, M-04 |
| LIM-67 | Message content retention | Sent and failed messages are deleted by `retention.rs` `delivery` after 30 days when no live delivery plan or message schedule keeps them; delivery plans and recipients expire 7 days after terminal status. A draft/scheduled/processing message is never swept, so an abandoned draft lives forever. | **S** — only terminal messages have a window | `retention.rs` (`SQL_MESSAGES`); `platform_messaging_messages` | migration-lint §7 |
| LIM-68 | Video artifact garbage collection | Deleting a video or project cascades rows, but R2 artifacts under `videos/{projectId}/` have no GC ledger or listing sweep, so bytes remain permanently. | **S** — no video artifact ledger | `videos/storage.rs:133`; `storage/gc.rs` | retention F-04 |
| LIM-69 | Unbounded service tables | `retention.rs` now bounds transfers (1-day grace), migration history (30 days), notifications (90 days), messages (30 days), VCS jobs (7 days), usage events (180 days) and failed/canceled deployments (30 days). Still without retention: `platform_jwt_session_owners`, `platform_usage_gauges`, `platform_monitor_probe_signals`, `platform_monitor_usage_metrics`, review events/findings/usage/learnings, `platform_identity_email_conflicts`, `platform_project_deletions` (done rows) and `platform_oidc_jwks`. | **S** — the remaining tables have no bounded sweep | `retention.rs`; `docs/retention.md` §3.7-§3.13 | migration-lint M-11/M-17/M-32, §7 |
| LIM-70 | Dead-letter queue | `wrangler.toml` declares `max_retries = 5` and `fullboard-events-dlq-local`, but the DLQ does not exist, has no consumer and has no alarm. A poisonous message parks there; recovery still depends on the outbox/Cron. | **S** — no DLQ consumer | `wrangler.toml:69-80`; `events.rs:282-390` | operations §5.3; final-gaps B19 |
| LIM-71 | Key rotation re-seal | There is no re-seal or re-encrypt job for values written under an older `_APP_OPENSSL_KEY_Vx`. Rotation keeps old versions available but does not rewrite rows. | **S** — rotation is read-compatible only | `auth_secrets.rs`; `storage/files/encryption.rs` | operations §12.2/§13.2 item 4 |
| LIM-72 | Durable Object export | Realtime and MQTT Durable Object state is not exportable. A DO loss is recovered by client reconnect; there is no state backup. | **R** — DO storage is not in the D1/R2 backup path | `realtime.rs`; `mqtt.rs` | operations §12.5, §13.1 item 5 |
| LIM-73 | Certificate issuance | Certificate expiry is reported by the scheduled task, but issuance/renewal is delegated to the edge. Without Cloudflare custom-hostname credentials, no certificate is issued. | **X** — edge service and API token absent | `workers/certificates.rs`; `project/proxy.rs` | RFC line 400; deployment §11.8 |

---

## 8. Console

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-74 | Console frontend build | The Worker serves console redirects and APIs, not the Bun/TanStack bundle. `apps/console` was not installed, built or exercised; Bun and network dependencies are absent. `_APP_CONSOLE_URL` only redirects browser paths to a separately hosted console. | **X** — Bun absent; bundle not built | `console/redirects.rs:28-60`; `apps/console/package.json` | deployment §1; final-gaps D6 |
| LIM-75 | Console route status | Of 512 route sources, **241** are wired, **143** Cloud-only, **77** frontend-only, **1** placeholder (`advisor`), **50** local non-UI handlers, **0** blocked. Two navigation targets (`logs`, `errors`) have no route. The published 44 missing API call sites are stale. | **S/P** — most remaining Console surface is not portable or not implemented | `apps/console/src/routes`; `console-ui-coverage.md` §1-§5 | console-ui-coverage §1, §5; final-gaps §7 |
| LIM-76 | Console admin gaps | A Security view now lists/revokes passkeys and reads/rotates MFA recovery codes, but admin passkey creation is impossible (registration is the account ceremony); email/phone MFA factors cannot be removed through the API. Advisor remains a placeholder; project logs/errors are disabled “soon” links. Project-scoped avatar calls now have a project-session path, so the earlier blanket 403 caveat is stale. | **S** — UI flows not built or not backed by an API | `console-feature-gaps.md` §1, §7; `console-ui-coverage.md` §5 | console-feature-gaps §1, §7; console-ui-coverage §5 |

---

## 9. Delivery, parity and verification

| ID | Area | Exact behaviour | Class and reason | Owner (file / route) | Proof or scenario |
|---|---|---|---|---|---|
| LIM-77 | A/B parity | **A first seeded campaign has run; parity is not complete.** Docker 29.1.3, Compose 2.40.3, PHP 8.5.13 and Composer 2.7.1 are installed, the reference image `appwrite-parity:f5ceb0b9` is built, and `run-ab-parity.sh` executed 124 manifests against the frozen reference. The 45-entry project/team/user plan recorded 722 passed, 1,478 failed and 317 blocked scenarios; `http-origins`, `oauth2-callback`, `oauth2-mock`, `oauth2-start` and `users-impersonation` passed completely. Databases, collections, records, storage, messaging, compute and site logs still lack a reference-side seeder. See `docs/ab-parity.md` §9. **Update 2026-11-27:** the final candidate passes 2,996 of 3,023 A/B scenarios (106/124 manifests fully green); every remaining difference is a reference bug, an owner decision, a local-recipe environment limit or a seed limit (`docs/ab-parity.md` §20). | **P** — partial execution, known seed gaps | `crates/fullboard/migration/scenarios/`; `parity_http.rs`; `seed-reference.sh`; `seed-reference.php` | `docs/ab-parity.md` §8-§9; reported evidence directory |
| LIM-78 | Candidate-only scenarios | Fifteen manifests / 134 scenarios are not registered: `campaign`, `database-spatial`, `embeddings`, `health`, `mock-routes`, `realtime-admin-impersonation-proof`, `realtime-console-tail-proof`, `realtime-frame-limits-proof`, `realtime-minimum-factors-proof`, `realtime-presence-release-proof`, `realtime-relationship-peer-events`, `realtime-subscription-limits-proof`, `storage-buckets`, `storage-compression`, `webhooks`. These are not parity evidence. | **X** — registration gap, not a code gap | `parity_http.rs`; `parity_realtime.rs` | e2e-coverage §1; local-campaign inventory |
| LIM-79 | Remote deployment | No Cloudflare deployment or remote verification exists. `wrangler whoami` reports not authenticated; no `CLOUDFLARE_*` variable is present. A local provisioning script (`crates/fullboard/migration/provision-cloudflare.sh`) prepares the ordered commands but its `--apply` path has not run. The tracked configuration is local-only. | **X** — account credentials and resources absent | `crates/fullboard/worker/wrangler.toml`; `crates/fullboard/migration/provision-cloudflare.sh` | deployment §1, §16; provisioning §9-§11; final-gaps D7 |
| LIM-80 | Deploy blockers | `workers_dev=false`, `preview_urls=false`, no route or custom domain; D1 `database_id` is the zero UUID and the name ends `-local`; queues and all five R2 buckets are `-local` and do not exist. Deploying unchanged cannot work. | **X** — provisioning not done | `wrangler.toml:5-6,34-58,69-80` | deployment §1 blockers B1-B4 |
| LIM-81 | Missing secrets and identity | `_APP_OPENSSL_KEY_V1` is unset and the tracked `.env` value is the rejected placeholder. `AUTH_EMAIL_FROM` is unset, so the account recovery/verification/email-token routes return **503** and the cron mail senders skip pending rows. `_APP_DOMAIN`/`_APP_CONSOLE_URL` are unset, so browser origins are denied and console redirects fall back to localhost. | **X** — secret provisioning absent | `auth_secrets.rs:31-37`; `email.rs:9-12`; `origin.rs:150-188`; `cors.rs:38-61` | deployment §1 blockers B5-B7; §12 |
| LIM-82 | Plan and beta entitlements | The bundle is **5.73 MB gzip**, above the free 3 MiB limit and under the paid 10 MiB limit, so Workers Paid is required. Dynamic Workers (`worker_loaders`) is a beta with an account allowlist. Email Sending needs the service enabled on the zone and a verified sender. MQTT TCP needs Spectrum (LIM-28). | **X** — Cloudflare plan/product entitlements | `wrangler.toml`; deployment §3, §8, §7 | deployment §1, §3; operations §13.1 item 6 |
| LIM-83 | Operations and observability | `[observability]` declares Workers Logs and a 10% trace sample, but persistence is Paid-only, there is no alert delivery or external log sink, and the DLQ has no alarm. There is no CI deploy workflow; deployment and rollback are manual. Operator commands (`doctor`, `queue-*`, `maintenance`, `stats-resources`) always pass `--local`. | **S/X** — manual operations are the accepted model | `wrangler.toml:16-32`; `ops.rs:189-205` | operations §5.3, §13.2; deployment §1 |
| LIM-84 | Candidate freeze | Local D1 is at `0099_list_cache.sql` (**99 of 131** applied, 32 pending); applied migrations were edited in place; `candidate-freeze.md` does not exist. `0139`–`0145` follow the repair-as-new-migration pattern; `0141` briefly had three files before renumbering to `0141`/`0144`/`0145`, so a freeze manifest must key on filenames/hashes, not numbers. A frozen candidate still cannot be reproduced from this local state. **Update 2026-11-27:** a clean final freeze exists at `3dcefc20ea` with 132 migrations; `verify-candidate`/`check-candidate` exit 0 (`docs/candidate-freeze.md`). | **X** — freeze manifest absent, local state stale | `migrations/`; `.wrangler/state` | migration-status “Schéma D1”, “Blocages externes” |
| LIM-85 | Documentation and registry drift | Several reports still describe an earlier tree: `final-gaps` A3 says schedules are inert (a consumer now exists), B10 says aggregates/geo are 501 (they are implemented; regex/joins/random remain), `console-api-coverage` says 44 call sites missing, `sdk-api-coverage` says 26 methods missing, `console-ui-coverage` rows 3-4 lack the new Security view, and `migration-status` repeats A3 and “search/geo in progress”. The registry itself moved from **99 implemented / 720 partial / 570 review / 112 discovered** in `final-gaps` to **504 / 336 / 570 / 91** in `registry-final` at 23:15. Regenerate or annotate before the freeze. | **X** — reports not regenerated before the freeze | `docs/final-gaps.md` §7; `migration-status.md`; `registry-final.md` | final-gaps §7; registry-final; this document's source checks |
| LIM-86 | Security and load proofs | Security fixes 1, 2, 3, 5 and 6 are fixed in source; finding 17 is partial (no concurrency cap or cache). The proofs (VCS, SigV4, avatars, webhooks, migrations) have no committed run log. Upload/HTTP findings remain open. `load-run` nominal/peak/noisy campaigns have not run. A static fix is not a verified fix. | **X** — disposable runtime absent | `security-verification.md` §“Verification limits” | security-verification; load-run; final-gaps D8 |
| LIM-91 | Timestamp text on the wire (owner decision 8) | REST and GraphQL answers now render `$createdAt`/`$updatedAt` at any depth, record `datetime` attributes and transaction `expiresAt` as `+00:00`, like `Model::formatDatetime()`/`DateTime::formatTz()`; stored rows keep the `Z` text, and record/transaction filters accept either spelling of an instant. Realtime frames, webhook bodies and function event payloads are built from the stored rows and still carry `Z`; other catalogs (users, teams, messaging, …) compare a filter value as stored text, so a `Z`/`+00:00` mismatch there still misses. | **P** — wire alignment done at the HTTP boundary; event payloads and non-record filters are not yet aligned | `http.rs` (`wire_datetime`, `wire_response_datetimes`); `lib.rs` (`handle_request`); `records.rs` (`record_model`); `records/writes.rs` (`public_record`); `database_queries.rs` (`stored_datetime_form`); `transactions.rs` (`MODEL`) | `http.rs` unit tests; `scenarios/database-collection-deletes.json`, `database-schema-deletes.json`, `database-relationship-select.json`, `record-filter-operators.json`, `record-attribute-operators.json` (`+00:00` patterns) |
| LIM-92 | A/B runtime API endpoint | **Added 2026-11-27.** In the A/B harness a reference runtime cannot reach the reference API: `APPWRITE_FUNCTION_API_ENDPOINT` is `<protocol>://<_APP_DOMAIN>/v1` (general.php:523-525, Workers/Functions.php:705-706), the harness sets `_APP_DOMAIN=127.0.0.1`, and inside an executor runtime container that is the container's own loopback. The reference has no separate endpoint variable, the executor (`openruntimes/executor:1.3.7`) offers no extra-hosts option, and moving `_APP_DOMAIN` to a name reachable on the `runtimes` network changes the platform host of every other manifest. `compute-runtime-api` (2 scenarios) therefore answers the branded 500 page on the reference and 200 on the candidate. | **X** — harness environment, not a candidate gap | `run-ab-parity.sh` `compose_cmd`; `fixtures/runtime-api/` | `docs/ab-parity.md` §19 |
| LIM-93 | A/B SSR site seed | **Added 2026-11-27.** The A/B reference cannot build the Next.js SSR fixture offline (framework server `helpers/next-js/server.sh` needs a Next.js build and `npm install next`), so `worker_ssr_domain`, `project_variables_site_*` (2) and `compute_runtime_metadata_site_uses_its_runtime_and_deployment` stay a seed limit (`ab-programs.json` `reference: "skip"`). | **X** — offline reference build | `ab-programs.json` | `docs/ab-parity.md` §18-§19 |

---

## 10. Cloud-only surfaces

These 15 surfaces have **no HTTP route under `src/Appwrite/Platform/Modules/**`
in this repository's PHP reference**. They are Appwrite Cloud control-plane
APIs, or newer APIs absent from this reference. They are not Worker route gaps
and cannot be implemented from this source. Counts are Console call sites from
`console-api-coverage.md`; the 15 account for 484 of the 554 frontend-only call
sites.

| ID | Surface | Console call sites | Why it cannot be ported | Class |
|---|---|---:|---|---|
| LIM-C01 | Custom domains and DNS | 107 | No PHP route; Cloud DNS control plane | **C** |
| LIM-C02 | Organization billing, invoices, add-ons, credits | 86 | No PHP route | **C** |
| LIM-C03 | AI agent / assistant | 67 | No `/v1/agent/**` route in this fork | **C** |
| LIM-C04 | App distribution (`apps`) | 59 | No PHP route | **C** |
| LIM-C05 | Dedicated PostgreSQL | 31 | Cloud-only product | **C** |
| LIM-C06 | Dedicated MySQL | 25 | Cloud-only product | **C** |
| LIM-C07 | Product analytics | 23 | No PHP route | **C** |
| LIM-C08 | OAuth2 provider server (consent/token/PAR) | 21 | No PHP route | **C** |
| LIM-C09 | WAF | 18 | Cloud-only product | **C** |
| LIM-C10 | Dedicated database backups | 16 | Cloud-only product | **C** |
| LIM-C11 | Affiliates | 13 | Cloud-only product | **C** |
| LIM-C12 | Cloud manager | 12 | Cloud-only product | **C** |
| LIM-C13 | Activities and audit feed | 3 | No PHP route | **C** |
| LIM-C14 | `/v1/account/zero` project claim | 2 | Cloud-only | **C** |
| LIM-C15 | Growth conversations | 1 | Cloud-only | **C** |

Two related non-API surfaces are also outside the Worker: the Console frontend
bundle (`apps/console`, 512 route sources) and the marketing/docs/media
frontend-only routes. They are counted in LIM-74/LIM-75, not here.

---

## 11. Reproduction and maintenance

Line numbers are a snapshot of the working tree. Re-grep the cited symbol before
acting on a row:

```sh
cd /home/mabza/.t3/projects/fullboard

# every explicit 501/500 boundary in the Worker
grep -rn --include='*.rs' -E 'http::error\((501|500)|unsupported\(|not_implemented\(' \
  crates/fullboard/worker/src

# every disabled/inert product table and the VCS job ledger
grep -rn 'platform_vcs_jobs\|platform_notifications\|platform_usage_events\|platform_monitors' \
  crates/fullboard/worker/src

# registered scenarios and candidate-only manifests
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_http.rs
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_realtime.rs

# local D1 state and pending migrations
npx wrangler d1 migrations list PLATFORM --local
```

When a row closes, move it to §13 with the source and proof that closed it. Do
not delete the row silently: the limitation counts in this document are used as
the delivery checklist for the final campaign.

---

## 12. Top 10 limitations by user impact

Ranking is by broken user flow first, then breadth, then security/compliance.

| # | Limitation | Rows | Why it ranks here |
|---:|---|---|---|
| 1 | **Messaging never leaves the platform** — only MQTT is dispatched; email, SMS and APNs plans wait forever; provider tests cover only Resend/Mailgun/SendGrid/Twilio/mock. | LIM-19, LIM-13 | The product accepts and schedules messages but cannot deliver them. This is the largest functional hole. |
| 2 | **LDAP and project SMTP are inert** — LDAP sign-in/test return 501; project SMTP settings are ignored for delivery and the test returns 501. | LIM-11, LIM-12 | Enterprise directory login is impossible and custom mail configuration has no effect. |
| 3 | **The Console frontend is not built or served** — the Worker only redirects to an externally hosted console; Bun is absent and the bundle was never exercised. | LIM-74, LIM-75 | Without a separately hosted build there is no UI for any API, including the ones that work. |
| 4 | **Git push does not create a deployment, and build results are not applied** — the VCS job queue is only drained by webhook traffic and has no build consumer; `/v1/jobs/event` is a signed no-op; template-into-connected-repo and rebuild paths return 501. | LIM-46, LIM-52, LIM-48, LIM-49 | The CI/CD story is advertised in the Console but cannot complete. |
| 5 | **Partial A/B parity and no remote deployment** — the seeded campaign recorded 700 passing scenarios; the remaining scenarios have not run under a complete reference seed. No Cloudflare credentials or resources exist; the tracked config is local-only. | LIM-77, LIM-79, LIM-80 | There is not yet evidence that the port behaves like the reference across the registered suite, and it cannot be deployed unchanged. |
| 6 | **Realtime and MQTT are partial** — console live tail is always refused, nine console/schema event families never arrive, MQTT 3.1.1 cannot authenticate, inbound publish/QoS 2/will/retain are absent. | LIM-20, LIM-21, LIM-24, LIM-25, LIM-26 | Live debugging and standard MQTT clients are unusable; the protocol is push-only and MQTT-5-only. |
| 7 | **The database query surface is incomplete** — regex, random order and joins return 501; search over a pending transaction view returns 501; aggregates/distinct/vector fail with a cursor, relation expansion or encrypted attributes. | LIM-30, LIM-31, LIM-32, LIM-33 | Console filters and SDK queries that work on Appwrite fail or silently narrow. |
| 8 | **Video is metadata-only** — no transcoder, renditions stay pending, thumbnail resize/format conversion return 501. | LIM-07, LIM-06 | Every video workflow that needs a derivative is blocked. |
| 9 | **Background products are partly inert** — monitors are implemented but not scheduled, usage events are never produced, notifications are produced lazily, and advisor/reviews have no engine. | LIM-57, LIM-58, LIM-59, LIM-54, LIM-56 | Several Console screens look functional but can never produce a result. |
| 10 | **Storage rejects configured features** — zstd and antivirus return 501/400, S3 multipart and folder markers return 501, metadata stripping rejects TIFF/HEIC/AVIF. | LIM-01, LIM-02, LIM-05, LIM-04 | A bucket can be configured into a state where uploads fail; AWS SDK multipart clients cannot use the gateway. |

Honourable mentions: Cloud-only surfaces (LIM-C01-C15) are the largest parity
gap by call-site count, and the 22 uncounted abuse routes (LIM-60) are the
largest remaining availability exposure.

---

## 13. Former gaps now covered

These were open in an earlier audit or RFC paragraph and are now implemented in
the tree. They must not be re-reported as current gaps without re-checking the
cited source.

| Former gap | Current evidence | What remains |
|---|---|---|
| All 851 reference HTTP declarations missing dispatcher arms | `final-gaps` §1: **851 / 851** have an arm and a handler; all 79 Account, 47 Users, 132 Project, 34 Functions, 27 Sites, 52 Messaging, 14 Storage, 13 Teams, 16 Organization, 8 Locale, 15 Health, 19 Mock, 12 Proxy and 25 Videos declarations are served | Route-level only; behavioural parity is not claimed |
| 15 missing route families (webhooks, team photos, DocumentsDB/VectorsDB indexes, relationship aliases) | `webhooks.rs:99-121`; `avatars.rs:31-45`; `catalog_writes/indexes.rs:69-115` | Proofs outstanding for the newly wired routes |
| Project schedules are never consumed (final-gaps A3) | `workers/schedules.rs` bridges recurring functions and dispatches one-shot execution/message rows; migration `0138_worker_schedules.sql`; `worker-scheduler-proof.mjs` covers 11/11 including console schedules | `final-gaps` A3 and `migration-status` are stale |
| Migration imports/exports run inline and block the request | `migrations/transfer.rs:158,274` only calls `jobs::create`; `events.rs:132-133` calls `migrations::scheduled`, which claims jobs and runs bounded batches | External provider jobs are accepted then failed, and report routes return 501 (LIM-61) |
| SMTP and LDAP test routes return a false 204 | `project/smtp.rs:282-297` and `project/ldap.rs:338-349` now return honest **501** | The underlying transports are still absent (LIM-11/LIM-12) |
| VCS deployments are GitHub-only | `compute/remote.rs` parses GitHub, GitLab, Gitea, Bitbucket, Entire and Origin | Entire/Origin archives return 500; the VCS job queue has no build consumer (LIM-46/LIM-47) |
| Security findings 1, 2, 3, 5 and 6 | VCS admin grant (`vcs.rs:435-480`), placeholder key rejection (`storage/files/encryption.rs:103`), S3 SigV4 hex compare (`s3/auth.rs:132-190`), webhook Cron drain (`events.rs:54`), migration export envelope (`migrations/transfer.rs:1538-1616`) | Finding 17 is only partially fixed (no concurrency cap/cache); proof logs not committed; findings 4, 10, 17, 18 and residuals remain (LIM-86) |
| Database aggregates, distinct, groupBy/having, spatial filters and vector distance are 501 (final-gaps B10 blanket claim) | `records.rs:432-560` `shaped_read`; `database_queries.rs:917-1000` shape SQL; `database_queries.rs:1411-1523` distance/geometry/vector SQL; `database-spatial-proof.sql` 28/28 | Regex, random order and joins remain 501 (LIM-30); cursor/relation/encrypted combinations remain 501 (LIM-31) |
| DocumentsDB/VectorsDB index writes and relationship aliases missing | `catalog_writes/indexes.rs:69-115`; `catalog_writes.rs` relationship aliases | Behavioural proofs outstanding |
| Console has nine blocked routes | `console-ui-coverage.md` §4.2: **0 blocked**; SMTP/LDAP, video profiles, templates, VCS, users MFA and passkeys are dispatched | Several are wired but partial (LIM-12, LIM-46-LIM-51) |
| Console passkeys and MFA recovery codes had no screen | `console-feature-gaps.md` §1: a Security view at `/projects/$projectId/auth/users/$userId?view=security` lists/revokes passkeys and reads/rotates recovery codes | No admin passkey create; email/phone MFA delete still unsupported (LIM-16) |
| `/stores` and `/domains/continue` were reachable without a self-hosted guard | `console-feature-gaps.md` §6: both routes have `beforeLoad` `isCloudProfile()` guards and redirect to the project overview/account | The underlying Cloud APIs remain unavailable (LIM-C01, LIM-C04) |
| 29 missing importers | All 29 SQL importer families are registered in `main.rs`, including `record-relations-sql`, `webhooks-sql`, `notifications-sql`, `alerts-sql`/`monitors-sql`, `schedules-sql`, `project-secrets-sql`, `project-transfers-sql` (8 proof scenarios in `fixtures/project-transfers-proof.mjs`), `avatars-sql` and `vcs-sql`; `alertsUnsubscribed` is imported by `users-sql` | Review chats and the media upload applier remain (LIM-63); imported transfers need a reissued secret (data-import §6.5) |
| Avatar and video object import | `avatars-objects`/`videos-objects` are registered (`main.rs`), prepare a SHA-256 `objects.jsonl` with key/MIME/coverage, and are covered by `fixtures/media-objects-proof.mjs` | No `-local` twin uploads the manifest; the operator must PUT it (LIM-63) |
| Console notifications had no producer | `notifications/producer.rs` materialises notices from `platform_outbox` and `platform_monitor_alerts`, bounded by a cursor in `platform_worker_jobs`; `fixtures/notifications-producer-proof.mjs` | Drained lazily on the list route, not Cron (LIM-58) |
| Monitor evaluation had no implementation | `alerts/evaluate.rs` claims due monitors, runs HTTP/TCP/DNS/SMTP probes, writes probe signals and applies alert transitions | Not called from the Cron matrix; usage metrics have no producer (LIM-57) |
| No retention for transfers, migrations, notifications, messages, deployments or VCS jobs | `retention.rs` (called by `workers/maintenance.rs` on the Cron matrix) plus `0141_retention.sql` indexes; each family is bounded and skips a row a live job still owns | JWT owners, usage gauges, probe signals, review history and identity conflicts still have no sweep (LIM-69) |
| SMTP/LDAP passwords stored in clear project metadata | `0144_project_metadata_secrets.sql` adds the `platform_project_secret_backfill` work list, the `platform_project_plaintext_secrets` view and four guard triggers; `project-secrets-sql` seals the values with the instance key | Run it after `projects-sql`; a missing key aborts the command |
| Plaintext project-transfer secret (migration-lint M-02) | `0111_project_platform.sql` adds `sealed_secret`; `transfers.rs` seals on create, opens on claim and `seal_legacy` reseals old rows | Imported `sealed:unavailable` transfers are not claimable until reissued |
| Global unique key/platform ids (migration-lint M-09) | `0139_project_scoped_ids.sql` replaces the indexes with `(project_id,id)` and rebuilds `platform_client_registrations` | Verify the remote schema has `0139` applied |
| Compute deployments had no resource index (migration-lint M-07) | `0140_compute_deployment_lookup.sql` adds `platform_compute_deployments_by_resource` | Re-run `EXPLAIN QUERY PLAN` on a large project |
| VCS jobs were never consumed or pruned (migration-lint M-08) | `vcs.rs` `scheduled`/`process_jobs`/`prune_jobs`; `fixtures/vcs-proof.mjs` asserts consumption and pruning | Not on the Cron matrix; builds still have no consumer (LIM-46) |
| Config mismatches `rows.read`, `documents.read`, `war` | `project/keys/scopes.rs:39,46`; `s3.rs:67` (11 formats) | `config-coverage-proof.mjs` was not rerun (final-gaps D5) |
| Catalog search on databases, collections, tables, buckets and files (pagination P-09) | `database_queries.rs:585-605` admits those catalogs; `catalog_search_fields` at `:1727-1739` provides substring search; query-level identity search uses the same path | `/v1/users/identities?search=` and search over a pending transaction view remain (LIM-32) |
| Relationship, cascade, nested, encryption, list-cache and linked-collection batches unproven | RFC table: cascade/one-way 115/115, list cache 15/15, relation delete 32/32, update 17/17, one-way 53/53, select 32/32, two-level nesting 28/28, encrypted 7/7, deferred/batch encryption 47/47, linked-collection delete 23/23, storage upload 10 checks, messaging 7 checks, GraphQL 22/22, compression 11 checks, spatial 28/28 | These are candidate proofs, not A/B parity (LIM-77) |
| Avatar project-scoped photo calls always 403 | `avatars/photo.rs:120-198` accepts a project session, a scoped key, and a console proof; the earlier blanket caveat in `console-ui-coverage` is stale | Verify on a running Worker |
| Owner decisions 1, 2, 3 and 6 of [product-decisions.md](product-decisions.md) (2026-11-27): a standard key was refused on a disabled service/protocol; `password`/`hash`/`hashOptions` were always empty (P-01); provider tokens were withheld from keys (P-02); `X-Fallback-Cookies` was withheld from every browser origin (P-21) | Aligned with the reference: `access.rs` (`require_project`, key branch) and `webhooks.rs` let a project key through both switches; `account/users.rs` `USER_MODEL`/`REDACTED_MODEL`; `account/identities.rs` and `account/user_sessions.rs` decrypt the provider tokens for keys; `session.rs` `fallback_allowed` follows `domainVerification`. Proofs: `access-proof.mjs`, `console-admin-proof.mjs`, `users-admin-proof.mjs`, `security-headers-proof.mjs`, `worker/proofs/session-security-proof.mjs` | The privacy risks of P-01/P-02/P-21 are accepted as reference behaviour (`privacy.md` status notes) |
| A migration retry reset the visible state to `pending`/`init` | `migrations/jobs.rs` `retry` only queues the job (`claim_until_ms = -1`) and keeps the failed status, stage, counters and resource data until `claim_next` takes it, like the reference, whose `Update.php` never writes the status back | The reset happens when the Cron claims the job |

---
