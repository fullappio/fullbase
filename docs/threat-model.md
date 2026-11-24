# Threat Model — Rust/Cloudflare Appwrite Target

- **Date:** 2026-11-24
- **Scope:** the Worker in `crates/fullboard/worker` (HTTP, WebSocket, MQTT, S3 gateway,
  queue, cron, Durable Objects, R2, D1), the console API surface it serves, and the
  outbound integrations it calls. The PHP reference and `apps/console` are context, not
  targets.
- **Method:** static, read-only review. Assets, actors and trust boundaries are enumerated,
  then each boundary is analysed with STRIDE. Findings are classified with the same
  severity vocabulary as [`docs/security-review.md`](security-review.md). No code,
  configuration, migration, RFC or existing document was changed.
- **Status:** **Runtime and edge claims are unverified.** No `cargo` build, `wrangler dev`,
  Miniflare proof, HTTP request, S3 client, OAuth flow, DNS lookup or remote service was
  exercised while writing this document. Everything below is a source-level claim unless
  it explicitly cites a proof script that already exists in the tree. Those proofs were
  not run either.
- **Companion documents:** [`docs/security-review.md`](security-review.md) is the finding
  register for the modules reviewed on 2026-11-24; this document does not repeat its
  evidence. [`docs/upload-security.md`](upload-security.md) is the deeper upload/S3 audit,
  [`docs/http-security.md`](http-security.md) the header/cookie audit,
  [`docs/dependencies.md`](dependencies.md) the dependency audit and
  [`docs/final-gaps.md`](final-gaps.md) the functional gap register.
  [`docs/architecture.md`](architecture.md) describes the system shape;
  [`docs/deployment.md`](deployment.md) describes the deployment prerequisites;
  [`docs/data-model.md`](data-model.md) is the table inventory. Where a companion audit is
  more specific than this document, the companion wins; the affected row here is marked
  and linked.

## Snapshot and validity

The working tree is moving. At the time of writing:

- `HEAD` was `72430d61a0` and advanced several times during the review.
- The tree had roughly 90 tracked modifications and more than 160 untracked files.
- `crates/fullboard/worker/src/vcs.rs`, `s3/auth.rs` and `avatars/generated.rs` existed on
  disk but were **not tracked by `HEAD`**; `lib.rs` in `HEAD` did not reference them.
  A checkout of `HEAD` alone therefore does not reproduce the reviewed Worker.
- `docs/security-verification.md` **does not exist** in the tree at this snapshot. This
  document does not assume its contents. When it lands, its runtime evidence should be
  used to move the `Fixed / unverified` rows below to `Verified`.
- `docs/upload-security.md`, `docs/http-security.md`, `docs/dependencies.md` and
  `docs/final-gaps.md` appeared while this document was being written. Their findings are
  incorporated by reference: upload/S3 gaps in R33–R34, cookie/header gaps in R31, and
  dependency gaps in R29. They were not re-reviewed line by line here.

Consequences:

1. **Citations are to the working tree, not to a commit.** Line numbers drift; function
   and module names are the stable anchors.
2. **The security review is stale in both directions.** Many findings it records as
   confirmed are remediated on disk (see §7), and at least one new gap is not in it (§8).
   Do not use the review's executive summary as the current state.
3. **A security claim cannot be closed against an untracked file.** "Fixed / unverified"
   in this document means "the current bytes contain the control"; it does not mean the
   control shipped, was reviewed, or passed a test.

This is a release-integrity gap in its own right (G4, §8.2).

**At a glance:** 11 assets, 9 actors, 13 trust boundaries, 34 risks (5 open code
gaps, 1 process gap, 7 fixed-but-unverified, 13 residual, 8 mitigated), 22 invariants
(15 hold, 5 partial, 1 unverified, 1 does not hold).

---

## 1. Scope and assumptions

### 1.1 In scope

| Surface | What is analysed |
|---|---|
| Public API | Host proxy, CORS/origin, dispatch, credential resolution, module authorization, response shaping |
| Console/admin | `mode=admin`, `project::GRANTED`, project directory, organization/team roles, impersonation |
| Realtime | `/v1/realtime` WebSocket upgrade, channel authorization, presence, event delivery |
| MQTT | `/v1/mqtt` WebSocket, MQTT over TCP (`#[event(connect)]`), CONNECT auth, subscriptions, QoS cursors |
| S3 | SigV4 header and presigned authentication, bucket/object mapping, scope enforcement |
| Storage | Upload policy, ACLs, file tokens, multipart, range delivery, compression, encryption, previews |
| Compute | Functions/Sites deployment, build artifacts, Dynamic Worker loading, runtime gateway, ephemeral keys |
| Egress | Avatars (image, favicon, screenshot, QR), webhooks, migrations (import/export/providers), VCS providers, SMTP, embeddings, Cloudflare Custom Hostnames |
| Data plane | D1 (`PLATFORM`), R2 (`FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS`), Durable Objects (`REALTIME`, `MQTT`), `EVENTS` queue, cron |
| Build/deploy | `build.rs` inputs, Cargo/npm lockfiles, CI workflows, Wrangler configuration, operator secrets |

### 1.2 Out of scope

- The PHP reference runtime and its Compose deployment.
- `apps/console` (Bun/TanStack UI) source. Its API calls are in scope; its XSS surface is
  not. A console XSS would still matter because the console session is the admin
  credential — see R19 and B3.
- Cloudflare's own control plane, D1/R2/DO implementation, TLS termination and WAF. Their
  behaviour is treated as a deployment assumption, not a proven control.
- Physical access, insider operators and account takeover of the Cloudflare account.
  These are represented as the operator actor and R32; they are not modelled further.
- The browser service behind `_APP_BROWSER_HOST`. It is an external trust boundary
  (R9).

### 1.3 Security assumptions that must hold for this model

1. TLS terminates before the Worker; `X-Forwarded-*`/`CF-Connecting-IP` cannot be forged by
   an Internet client.
2. `_APP_OPENSSL_KEY_V*` is a high-entropy secret, not the shipped placeholder, and the
   Worker secret store is not readable by tenants.
3. The Cloudflare account, the D1 database, the R2 buckets and the Worker Loader binding are
   operated by the same trusted operator.
4. The `EVENTS` queue and cron are not reachable by tenants; only the Worker can enqueue.
5. A project is the tenant unit. A user who is a member of two projects is trusted to
   distinguish them; the platform must still enforce the boundary.
6. The browser service, when configured, is expected to enforce the same private-address
   policy as the Worker. This repository cannot verify that (R9).

If any assumption fails, the corresponding residual risk becomes an open gap; the
invariants in §9 no longer imply isolation.

---

## 2. Assets

| ID | Asset | Where it lives | Why an attacker wants it | Primary exposures |
|---|---|---|---|---|
| A1 | Tenant data: schemas, records, indexes, relations, transactions | D1 `platform_*` tables, `response`/`document` JSON | Cross-tenant read/write, business data, credentials stored by tenants | API, GraphQL, migrations export, list cache, backups |
| A2 | Tenant objects: uploads, previews, exports, site assets, function bundles | R2 `FILES`, `SITES`, `BUILDS`, `FUNCTIONS`, `AVATARS` | Data theft, malware hosting, source disclosure | Storage API, S3 gateway, static host, signed URLs, range reads |
| A3 | User credentials: passwords, MFA/OTP seeds, passkeys, recovery tokens, session cookies | D1 sealed columns, `platform_sessions`, `platform_passkeys` | Account takeover, lateral movement into teams | Login, MFA, reset, session cookie, OAuth2/OIDC callbacks |
| A4 | Project credentials: standard keys, JWTs, ephemeral/dynamic grants, file tokens, S3 signatures | D1 digests + sealed copies, signed tokens | Full project API access, S3 access, privilege escalation | `X-Appwrite-Key`, `X-Appwrite-JWT`, S3 `Authorization`, `?token=` |
| A5 | Provider tokens: VCS installation/OAuth tokens, Git provider app secrets, SMTP passwords, messaging provider keys, embedding API key, Cloudflare API token | Sealed D1 columns, Worker secrets | Repository access, mail/SMS abuse, infrastructure control | VCS API, webhook delivery, SMTP send, Custom Hostnames |
| A6 | Instance secrets and encryption keys: `_APP_OPENSSL_KEY_V*`, `_APP_REVIEWS_SECRET`, `_APP_NOTIFICATIONS_TRACKING_SECRET`, VCS webhook secrets | Worker secret bindings | Decrypt every tenant's sealed data and files; forge JWTs | Operator surface, logs, error text, build artifacts |
| A7 | Build artifacts and runtime environment: function/site bundles, source staging, build logs, decrypted variables | R2 `BUILDS`/`SITES`/`FUNCTIONS`, D1 compute tables | Source theft, supply-chain injection, secret recovery | Deploy API, build pipeline, Dynamic Worker loader |
| A8 | Realtime and MQTT state: subscriptions, presence, event payloads, QoS cursors, partial packets | Durable Objects + D1 | Live data leakage, cross-tenant event injection, availability | WebSocket, MQTT, queue fan-out |
| A9 | Logs, audit and migration data: outbox/audit fields, webhook delivery logs, usage, exports | D1, R2, Workers Logs | Credentials in URLs, tenant data in exports, forensic gaps | API list endpoints, observability, retention jobs |
| A10 | Control-plane metadata: projects, organizations, teams, memberships, roles, `$permissions`, service flags, proxy rules, custom hostnames | D1 `platform_projects`, `platform_teams`, `platform_memberships`, proxy tables | Tenant takeover, cross-project access, domain takeover | Console API, project directory, proxy reconciliation |
| A11 | Availability and cost: D1 write capacity, R2 storage/egress, DO connections, queue throughput, Worker CPU, provider quotas | Cloudflare account | Denial of service, bill inflation, noisy-neighbour collapse | Public routes, guest writes, avatars, webhooks, MQTT |

**Classification:** A1, A2, A3, A5 and A6 are confidential; A4 is a bearer credential;
A10 is integrity-critical; A11 is availability-critical. A6 compromise is equivalent to
compromise of every tenant (R32).

---

## 3. Actors

| ID | Actor | Capabilities | Trust level | Entry points |
|---|---|---|---|---|
| P1 | Guest | No credential; can use public routes, guest-permitted record/file operations and OAuth callbacks | Untrusted | `/v1/*` public scopes, avatars, S3 presigned URLs, realtime guest sockets, MQTT (no credential → refused) |
| P2 | Project user | A session or JWT for one project; account, teams, permitted records/files, messaging, realtime | Untrusted, authenticated | `a_session_{project}`, `X-Appwrite-JWT`, `X-Appwrite-Session` |
| P3 | Team member | A P2 user with one or more team roles (`owner`, `admin`, `developer`, custom role, labels) | Untrusted, authenticated | Team/document permissions, `team:{id}/{role}` grants |
| P4 | Project key holder | A standard, ephemeral or dynamic key; scopes and one project | Untrusted server-side credential | `X-Appwrite-Key`, S3 access key ID, function/site ephemeral key |
| P5 | Console member | A console account and organization membership; can open the console UI | Untrusted, authenticated | `a_session_console`, `/v1/projects`, `/v1/organization/*` |
| P6 | Project admin | A P5 member whose console role and project `$permissions` grant the target project | Untrusted, privileged within one project | `mode=admin`, `project::GRANTED`, console project routes |
| P7 | Tenant runtime code | Function or Site code running in a Dynamic Worker with an ephemeral key and injected env | Untrusted code execution | `/v1/*` through `RuntimeGateway`, bindings passed by the loader |
| P8 | External provider | GitHub/GitLab/Gitea/Bitbucket/Origin/Entire, webhook receiver, SMTP relay, embedding service, migration source, Cloudflare API | Partially trusted; can be malicious or compromised | Provider callbacks, webhook destination, OAuth token exchange, DNS |
| P9 | Operator | Cloudflare account, Wrangler, Worker secrets, D1/R2 console, CI | Fully trusted, but a single point of failure | Deploy, secret rotation, D1 time travel, R2 lifecycle |

**Notes.**

- P5/P6 are separated because "has a console session" and "is a member of the target
  project" are different facts. The VCS finding in the security review was exactly the
  confusion of these two.
- P7 is an actor even though it runs inside the platform: the Dynamic Worker is untrusted
  code and its environment is the isolation boundary.
- P8 is not one trust level. A webhook receiver is attacker-chosen; a VCS provider is a
  registered integration; a migration source is operator-supplied but tenant-controlled.
- P9 can read every tenant. No application control changes that; only operator hardening
  and audit (R32) do.

---

## 4. Trust boundaries

```mermaid
flowchart LR
    subgraph Internet
      G[Guest P1]
      U[Project user P2/P3]
      K[Project key P4]
      C[Console member P5/P6]
      R[Tenant runtime P7]
      X[External provider P8]
    end
    subgraph Edge["Cloudflare edge"]
      W[Worker B1]
      RT[Realtime DO B4]
      MQ[MQTT DO B5]
      S3[S3 gateway B6]
      CX[Compute loader B8]
    end
    subgraph Data["Data plane B10"]
      D1[(D1 PLATFORM)]
      R2[(R2 buckets)]
      Q[[EVENTS queue + cron]]
      DO[(Durable Objects)]
    end
    subgraph Ops["Operator plane B13"]
      SEC[Worker secrets]
      CF[Cloudflare API]
      CI[CI / build B12]
    end
    G --> W
    U --> W
    K --> W
    C --> W
    W --> RT
    W --> MQ
    W --> S3
    W --> CX
    W --> D1
    W --> R2
    W --> Q
    Q --> DO
    W -->|egress B9| X
    CX -->|RuntimeGateway| W
    W --> SEC
    W -->|Custom Hostnames| CF
    CI -->|bundle| W
```

| ID | Boundary | What crosses it | Direction | Primary controls |
|---|---|---|---|---|
| B1 | Public HTTP API | Credentials, queries, bodies, headers, cookies | Inbound | TLS, host proxy, CORS/origin, `access::require`, module grants, body limits |
| B2 | Credential and session lifecycle | Passwords, OTPs, sessions, JWTs, cookies | Inbound/outbound | Abuse reservations, digest lookup, MFA factors, session invalidation, cookie flags |
| B3 | Console and admin plane | Console session, organization membership, project `$permissions` | Inbound | `console_proof`, `project::GRANTED`, project directory membership |
| B4 | Realtime WebSocket | Session/JWT, channels, filters, presence | Bidirectional | Origin check, per-project DO, ACL snapshots, role re-resolution |
| B5 | MQTT (WebSocket + TCP) | CONNECT credentials, topics, QoS packets | Bidirectional | CONNECT auth, subscription authorization, quotas, sealed fragments |
| B6 | S3-compatible gateway | SigV4 headers, presigned URLs, object bytes | Inbound | SigV4 verification, key digest, project binding, scope checks, expiry |
| B7 | Storage file plane | Bytes, metadata, ACLs, tokens, ranges | Bidirectional | ACL/token authorization, size/type policy, encryption, sanitization |
| B8 | Compute / Dynamic Workers | Guest code, request, env, ephemeral key | Bidirectional | Isolate, verified bundle, sanitized headers, scoped env, `RuntimeGateway` |
| B9 | Outbound egress | URLs, payloads, tokens, DNS | Outbound | Public-host validation, redirect policy, time/size caps, quotas |
| B10 | Data plane | SQL, R2 objects, DO state, queue messages | Internal | `project_id` predicates, `GRANTED`, opaque keys, SHA verification |
| B11 | Custom hostname / proxy | Host header, DNS TXT/CNAME, Cloudflare API | Inbound/outbound | Domain disposition, ownership proof, TLS state, rule reconciliation |
| B12 | Build and supply chain | Source, generated code, dependencies, bundle | Inbound to deploy | Lockfiles, pinned actions/tools, OSV/Trivy/Semgrep, CI path filters |
| B13 | Operator secrets and key management | `_APP_OPENSSL_KEY_*`, provider secrets, D1/R2 access | Operator → platform | Wrangler secrets, rotation, least-privilege Cloudflare tokens |

---

## 5. STRIDE analysis by boundary

Severity and status use the §6 register. `R` references are defined in §6. A row marked
**Residual** is accepted or depends on deployment; it is not a code defect proven in this
tree.

### B1 — Public HTTP API

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Replay a stolen/guessed session, JWT, project key or ephemeral grant. | Session digest is compared in constant time (`session.rs` `resolve_credential`, `hash_equals`); JWT requires HS256, no `kid`, an expiry derived from `exp`/`iat` within a one-hour cap, and an optional `nbf` (`jwt.rs` `verify`, `access.rs` `jwt_claims`); key lookup is digest-based with expiry and project-header equality (`access.rs` `resolve_key`); ephemeral/dynamic grants are verified before the key row is read (`access.rs`). | R23 |
| **T** | Cross-tenant read/write by a query that omits `project_id` or `GRANTED`. | Every tenant statement is expected to carry `project_id`; admin routes use the single `project::GRANTED` predicate (`project.rs:42-72`). There is no row-level security: the SQL is the boundary. | R2 |
| **T** | Confused deputy: send `?project=<victim>` or `mode=admin` to a normal project route, hoping the route trusts it. | `access::require_project` rejects admin mode and any non-empty `Authorization` header (`access.rs:332-334`); admin-capable modules must call `console_proof` + `GRANTED` themselves. | R1, R6 |
| **R** | Repudiate an admin action. | Mutations write audit fields into `platform_outbox`, but retention is seven days and there is no immutable audit table. | R19 |
| **I** | Read secrets from error bodies, headers or stack traces. | `http::error` emits a fixed JSON shape and clamps status (`http.rs:56-72`); reviewed handlers do not format backtraces. The screenshot route is the exception (R20). Static-host, proxy-redirect and WebSocket responses return before `cors.apply`, so they do not get the global header baseline (`http-security.md` #1). | R20, R31 |
| **D** | Flood cheap public routes or send expensive bodies. | Per-route body limits (account 16 KiB, records queries 512 KiB, reviews/embeddings 1–8 MiB, VCS webhook 1 MiB), image/range caps and MQTT quotas. No global edge rate limit; guest writes are not throttled (R24). | R24, R27 |
| **E** | Reach a service the project disabled, or use a key to reopen it. | `project_enabled` checks account/locale, the route's service and the REST/GraphQL protocol; standard keys now pass the same gate (`access.rs:550-562`). Admin modules must re-check; admin-mode migrations does not (R6). | R6 |

### B2 — Credential and session lifecycle

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Credential stuffing or OTP brute force against login, reset, MFA, OAuth2 or passkey routes. | `account::abuse::Reservation` is used by sessions, password change, phone, passkey, MFA, OAuth2 start/complete, email tokens and JWTs; counters are project-scoped and prune in cron (`account/abuse.rs`). | — |
| **T** | Fixate or revive a session after logout, password reset or block. | Session rows carry `expires_at_ms`, `factors`, and the project carries `sessions_invalidated_at_ms`; the active predicate checks all of them (`session.rs:15-23`, `resolve_jwt`). | — |
| **I** | Steal the session cookie via script or cross-site request. | Cookie is `HttpOnly`, `SameSite=None` with `Secure` only on HTTPS (`session.rs:216-231`); CORS denies a disallowed `Origin` before dispatch (`lib.rs:90-100`), so a browser form POST with cookies is refused. The legacy duplicate has no `SameSite`; on plain HTTP the modern browser rejects the primary cookie and the legacy cookie becomes effective (`http-security.md` #2). Deployment must enforce HTTPS. | R19, R31 |
| **R** | Deny that a credential was issued or revoked. | Session/secret rows are project-scoped; there is no user-visible issuance log beyond the outbox. | R19 |
| **D** | Exhaust the auth-attempt table or lock out a victim. | The reservation is atomic and windowed; a per-IP and per-subject limit is applied. A determined attacker can still consume a victim's subject budget (lockout). | Residual |
| **E** | Use a JWT together with a cookie, or a legacy JWT without a session owner. | JWT + session is refused (`JwtAndSession`); legacy tokens require `platform_jwt_session_owners` and an unambiguous session ID (`session.rs` `resolve_jwt`). | — |

### B3 — Console and admin plane

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Use any console account to reach another tenant's admin API. | `console_proof` proves only a console session; every project-scoped admin route must then call `project::GRANTED`, which joins the console session to the target project's `teamId`, confirmed membership, role and `$permissions` read grant (`project.rs:42-72`). VCS previously skipped this (R1). | R1 |
| **T** | Use a project role that the project metadata removed from `$permissions`. | `GRANTED` checks `read("team:<teamId>/<role>")`; the VCS session branch now carries the same predicate (R5). A module that hand-writes a role check instead can drift. | R5 |
| **T** | Use an admin-mode route for a project whose service is disabled. | VCS re-checks `rest_enabled` and `services.vcs` (`vcs.rs` `disabled_response`); migrations branches to `console_proof` + `GRANTED` before `require_project`, so `mode=admin` skips the service/protocol gate (R6). Reviews calls `require_project` first and is therefore gated. | R6 |
| **I** | Enumerate foreign projects by response differences. | VCS returns `project_not_found` for a foreign console account, matching an absent project (`vcs.rs` authorize); `GRANTED` returns no row. Other admin routes should follow the same shape. | — |
| **R** | Perform a destructive admin action without an attributable record. | `platform_outbox.actor_id`/`audit_event` records the actor for event-emitting mutations; retention is short. | R19 |
| **E** | Impersonate a user or another tenant's administrator. | Impersonation requires `impersonator: true`; targeted mutations are read-only; realtime re-resolves the target and closes on role change (`architecture.md` §6.4; `realtime.rs`). | R7 |

### B4 — Realtime WebSocket

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Open a socket with a stolen cookie, a JWT, or an admin-mode header. | `realtime::authenticate` resolves a session or JWT; admin mode requires a console credential and `admin_authentication`, which checks project membership; a key is accepted only as a standard key (`access::resolve_standard_key`) (`realtime.rs:796-900`). | R7 |
| **T** | Subscribe to another project's channels or inject an event. | One `Realtime` DO per project, named by project ID; subscriptions are checked against `permissions::caller_roles` and ACL snapshots; the socket cannot publish project events. | R2 |
| **I** | Receive an event the caller's roles should not see. | Delivery filters by subscription and ACL; guest subscriptions are refused when the project policy denies guests (`realtime.rs:392-460`). | — |
| **D** | Exhaust DO connections or message throughput. | `PROJECT_CONNECTIONS`/`room_limit`, message rate limit and slot reuse; a single hot project can still saturate its DO (R28). | R28 |
| **E** | Keep admin privileges after the console membership or target changes. | The socket re-resolves the caller and target on delivery; it closes when the target, membership, team or role set changes (`realtime.rs`; `realtime-edges-proof.mjs`). | — |

### B5 — MQTT (WebSocket and TCP)

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Connect with a forged or cross-project credential. | `Identity::authenticate` accepts only `appwrite-session` or `appwrite-jwt`, resolves them for the CONNECT project, requires `enabled` and MFA factors (`mqtt/auth.rs:20-60`); no API key is accepted. | — |
| **T** | Subscribe to another project's topics or publish to them. | Subscriptions are authorized against the identity's project and ACL (`mqtt/subscriptions.rs`); `presences-mqtt-proof.mjs` covers cross-project denial. | — |
| **I** | Recover a partial packet or session secret from DO state. | Partial packets are sealed with `auth_secrets` (`mqtt.rs:129-165`); the DO stores identity, not the raw credential. | — |
| **D** | Open many connections/subscriptions, or hold a TCP socket. | Per-user connection limit (`_APP_LIMIT_MQTT_CONNECTIONS`, default 32), subscription/filter limits, keep-alive, 16 shards, D1-scoped rate counters (`mqtt/auth.rs` `limit`, `admit`). A shard can serve several projects (R28). | R28 |
| **E** | Re-authenticate as a different user or keep a revoked session alive. | MQTT 5 AUTH may only renew the same user (`mqtt.rs:282-302`); `Identity::active` re-checks the session, factors and invalidation; revocation closes the socket (`presences-mqtt-proof.mjs`). | — |
| **S/T** | Intercept TCP MQTT credentials. | TLS is not in this repository: `#[event(connect)]` receives a Spectrum-forwarded socket. The deployment must terminate TLS before it; otherwise credentials cross the network in clear (R31). | R31 |

### B6 — S3-compatible gateway

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Forge a SigV4 signature, replay a captured request, or use a key from another project. | HMAC is hex-encoded before constant-time comparison (`s3/auth.rs:163`); the credential project is the access key ID; the secret is opened from the sealed key row; key expiry is checked; scopes are enforced per operation; `host` is required in `SignedHeaders`; `UNSIGNED-PAYLOAD` and `streaming-*` are refused for header-signed requests (`s3/auth.rs:127-136`, `:268-275`). | R22 |
| **T** | Read or copy an object from another project. | Bucket and object queries include `project_id`; copy sources are read through the same project scope; logical keys are never R2 paths (random mutation tokens). | R4 |
| **T** | Write an SVG/HTML or a mismatched file through S3, bypassing the storage content policy. | The S3 write path checks the filename extension and normalizes the content type, but skips the storage `validateContent()`/SVG sanitizer (`upload-security.md` #2). | R34 |
| **I** | Learn a secret from an S3 error. | `xml::error` returns a generic code/message; no secret or stack trace. | — |
| **D** | Send a large headerless body; it is buffered before SigV4. | `s3.rs` calls `request.bytes()` before `session.authenticate()` and has no streaming cap (`upload-security.md` #1). A 100 MB body can be materialized before the signature is checked. | R33 |
| **D** | Abuse presigned URLs or large lists. | Presigned expiry is capped (`MAX_PRESIGNED_EXPIRY`), clock skew 15 minutes, pagination limits; the edge has no S3-specific rate limit. | R22 |
| **E** | Use a presigned URL after key rotation or project deletion. | Key expiry and project-scoped row lookup; deletion cascades the key and bucket. A still-valid presigned URL is a bearer credential until it expires (R22). | R22 |

### B7 — Storage file plane

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Read a file with no ACL or a leaked token. | Delivery requires bucket/file permissions or a valid file token; tokens are project/bucket/file/object-bound, expiring and revocable; the token secret is sealed and never persisted in clear (`storage/tokens.rs`; `storage-acl-proof.mjs`, `storage-tokens-proof.mjs`). | — |
| **T** | Traverse out of the object namespace or overwrite another object. | R2 is a flat namespace and object keys are random; logical keys reject empty segments; file IDs are validated; multipart part numbers/ranges are bounded (`storage/files/*`, `upload_range.rs`). Display names can still contain `/`, `..` and bidi controls (`upload-security.md` #14), which is a naming/UX issue rather than filesystem traversal. | R13 |
| **I** | Recover plaintext from R2, a backup or a leaked object. | Per-file random 32-byte key, AES-256-GCM segments with AAD (version, index, last), key wrapped with `SHA-256(_APP_OPENSSL_KEY_V*)`; placeholder key is rejected and the upload fails closed (`storage/files/encryption.rs:95-105`; `storage-encryption-proof.mjs`). **Caveat:** multipart chunks are written as they arrive and the assembled object is encrypted at finalize, so a failed finalize can leave plaintext chunks (`upload-security.md` #3). | R32, R34 |
| **D** | Upload a huge object or a decompression bomb. | Hard-coded 30 MB bucket/S3 default; `_APP_STORAGE_LIMIT` is only quoted in error text and is not read (`upload-security.md` #11); single-upload/multipart caps, range caps, image pixel/memory limits. Whole objects are still buffered in several paths (R27). | R27, R34 |
| **E** | Upload executable content (SVG/HTML) or malware. | Extension/MIME checks, optional metadata strip, optional gzip, SVG allowlist sanitizer + `default-src 'none'; sandbox` on SVG responses; antivirus is **disabled** in `wrangler.toml` (`APP_STORAGE_ANTIVIRUS = "disabled"`). The S3 path skips the sanitizer and SVG detection only inspects the first 2 KB (`upload-security.md` #2, #9). | R14, R31, R34 |

### B8 — Compute and Dynamic Workers

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Guest code calls the API as its developer, another user, or an admin. | The execution receives a signed ephemeral grant with runner scopes, a project check and an expiry just past the timeout; it is not admin-capable; D1 stores only its fingerprint (`compute_runtime.rs`; `access.rs` `resolve_key`). | R8 |
| **T** | Guest code reaches `/v1/projects`, admin mode, another project, `CONNECT` or `Upgrade`. | `RuntimeGateway` accepts only the instance origin, a `/v1/` path, a matching project header/query, no admin mode, no `CONNECT`, no `Upgrade`, and rejects `/v1/projects*` (`compute_runtime/gateway.rs`; `compute-execution-proof.mjs` `runtime_gateway_denials`). | R8 |
| **I** | Guest code reads the caller's cookies or `x-appwrite-*` headers. | Incoming headers are sanitized: all `x-appwrite-*` and fallback cookies are removed; `a_session_*`/`a_jwt_console` are stripped; only execution/trigger/user headers are added back (`compute_runtime.rs:296-310`). | — |
| **D** | A guest monopolizes CPU, memory or the loader. | Execution timeouts, bundle/runtime limits, per-deployment concurrency; the Worker is a shared monolith (R27). | R27 |
| **E** | Load a tampered bundle or another deployment's bundle. | `BUILDS` object size and SHA-256 digest are checked before loading (`compute_runtime.rs:234-256`); the R2 key is deployment-scoped. Build provenance is a separate gap (R29). | R29 |

### B9 — Outbound egress (avatars, webhooks, migrations, VCS, SMTP, embeddings, Cloudflare API)

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | SSRF: submit `http://169.254.169.254/`, `http://redis:6379/`, or a hostname that resolves private. | Avatars require an absolute HTTP(S) URL on a public suffix or public IP, reject userinfo and private/loopback/link-local/documentation/multicast ranges (`avatars/generated.rs` `public_url`); webhooks require a public suffix-style host and re-check at delivery (`webhooks/url.rs`); migrations validate provider/database hosts (`migrations/providers.rs` `public_host`); SMTP validates host/IP; embeddings uses one configured endpoint. | R9, R10 |
| **T** | Redirect a validated public URL to an internal target. | Avatar image/favicon and screenshot follow redirects manually with re-validation on every hop; screenshot resolves the chain before calling the browser and sets `allowRedirects: false`; webhooks use `RequestRedirect::Manual` and treat 3xx as failure; VCS provider calls use `RequestRedirect::Error` (`vcs.rs:1016`). The browser's own subresources remain outside this control (R9). | R9 |
| **I** | Leak a token in a URL, log or error. | Webhook logs keep origin+path only and replace transport errors with a fixed category (`webhooks/delivery.rs:98-105`, `:406`); VCS provider failures are reduced to status/transport/invalid; screenshot errors still include the raw error (R20). | R17, R20 |
| **D** | Use the platform as an open image proxy, webhook cannon or migration scanner. | Avatar routes have a per-IP fixed-window quota (`avatars/generated.rs:176`); webhook timeout 15 s and response cap 5 MB; avatar fetch 10 MB/5 hops; migration provider network is disabled. | R26 |
| **E** | Point a webhook at a host that later changes DNS to a private address. | The Workers runtime resolves and connects in one step, so the code cannot pin the answer; this is documented as residual (`avatars/generated.rs` module note; `webhooks/url.rs`). | R10 |
| **E** | Use a self-hosted VCS endpoint that redirects to capture a bearer token. | Provider API and token-exchange requests set `RequestRedirect::Error`; receipts require `exp`/`iat` and a one-time nonce (`vcs.rs:2317-2370`). | R11 |

### B10 — Data plane (D1, R2, Durable Objects, queue, cron)

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Reach D1/R2/DO directly from the Internet. | They are Worker bindings; `wrangler.toml` exposes no public D1/R2 endpoint. Compromise requires the Worker or the Cloudflare account. | R32 |
| **T** | One tenant's row is read/written by another tenant's statement, or a cascade deletes the wrong rows. | `project_id` is the first key column and part of composite FKs; project deletion is one `DELETE FROM platform_projects`; R2 object keys are opaque. The boundary is procedural SQL, not RLS. | R2 |
| **I** | Read another tenant's event, presence or MQTT cursor. | DOs are per project (realtime) or sharded with project-scoped D1 rows (MQTT); event payloads come from D1 with project predicates. | R2 |
| **D** | A hot tenant fills D1, the outbox, the queue or a DO shard. | Bounded batches, cron recovery, seven-day outbox retention, queue DLQ (`max_retries=5`, `dead_letter_queue`), DO connection limits. There is no per-tenant D1 quota. | R27 |
| **R** | Event loss or duplicate delivery is invisible. | `platform_event_log(outbox_id)` with `ON CONFLICT DO NOTHING`; delivery IDs are stable; the outbox is the recovery path. | — |
| **E** | Change a DO class/storage kind or apply a migration out of order. | Append-only DO migration tags (`realtime-v1`, `mqtt-v1`); numbered D1 migrations with no down migrations; apply before code. | R27 |

### B11 — Custom hostnames and proxy

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | Send a forged `Host` to reach another project's site/function. | `proxy::route_host` matches `platform_proxy_rules`; the deployment's own hosts and ACME challenges are ignored; inactive rules 404; disabled `proxy` service returns service-disabled. | — |
| **T** | Claim a domain the tenant does not own. | Domain disposition rejects deployment hosts, reserved roots/labels and the deny list; ownership is proven with DNS TXT/CNAME and, when enabled, a Cloudflare custom-metadata claim (`project/proxy/*`). With `APP_PROXY_CLAIM_METADATA` disabled, `owns()` is always false — a deployment gap (architecture R8). | R31 |
| **I** | Read another tenant's certificate/TLS state. | TLS state lives in Cloudflare; the Worker stores rule metadata only. The API token is a Worker secret. | R32 |
| **D** | Create many hostnames or reconciliation jobs. | Rule count and job reconciliation are project-scoped; the Cloudflare API is rate-limited externally. | R27 |
| **E** | Leave a stale rule after project deletion or domain transfer. | Inactive/disabled rules 404; deletion feeds reconciliation. A stale Cloudflare hostname is an operator-visible cleanup issue. | R31 |

### B12 — Build, deploy and supply chain

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | A compromised dependency or GitHub Action runs in CI/deploy. | `Cargo.lock` and `package-lock.json`; `cargo --locked --offline`; `npm ci`; `worker-build` 0.8.7 and Wrangler pinned; every Action pinned to a full SHA; OSV scanner with two documented ignores; Trivy; Semgrep; CodeQL (JavaScript). | R29 |
| **T** | Poison a generated file through the PHP tree that `build.rs` parses. | CI path filters include the PHP inputs; the generated output is committed/build-time; review of `app/config` changes is the control. There is no signing of the generated artifacts (R29). | R29 |
| **I** | Read a secret from CI logs or build artifacts. | Deploy secrets are not in the repo; CI is local-only (no Cloudflare credentials in `rust-worker.yml`); the `.env` placeholder is rejected by the JWT/sealing/storage key paths. | R32 |
| **D** | Break the build or ship an incomplete bundle. | The Worker is built in CI (`rust-worker.yml`), migrations are applied to a temporary local D1 and a health smoke runs. The working tree at snapshot could not be reproduced from `HEAD` (G4). | G4 |
| **E** | Deploy untracked or unreviewed bytes. | `wrangler deploy` takes the local bundle; there is no provenance/signature check, and the checked-in `wrangler.toml` still names local resources and a zero UUID (R31). | G4, R31 |

### B13 — Operator secrets and key management

| STRIDE | Threat and realistic path | Mitigation (evidence) | Risk |
|---|---|---|---|
| **S** | An operator or a leaked Cloudflare token reads all tenants. | Cloudflare account IAM is the boundary; the repo has no additional control. One Worker secret set decrypts every tenant (R32). | R32 |
| **T** | Rotate a key incorrectly and make data unreadable or accept old tokens forever. | JWT accepts the current key plus configured old versions up to a missing version; sealed values name their version; storage envelopes name their version; `_APP_OPENSSL_KEY_OLDEST` bounds acceptance (`jwt.rs`, `auth_secrets.rs`, `storage/files/encryption.rs`). | R32 |
| **I** | Read a secret from `wrangler.toml` vars. | Only `APP_LOCALE`, `APP_STORAGE_ANTIVIRUS`, `APP_STORAGE_SIGNATURE` are vars; secrets are bindings. The root `.env` is the PHP Compose file, not read by the Worker. | — |
| **D** | Lose the instance key. | No KMS, no escrow, no recovery path in the repo. Loss means every JWT, sealed secret and encrypted object is unreadable. | R32 |
| **E** | Use the shipped placeholder key. | `auth_secrets::instance_key`, `jwt::Keys`, `vcs` state signing and `storage::master_key_for` all reject `your-secret-key`; storage fails closed with `encryption_key_missing`. | R32 |

---

## 6. Risk register

Status legend:

- **Open** — the gap is visible on disk and not remediated by a control in the same path.
- **Fixed / unverified** — the current bytes contain a remediation; no runtime proof was run
  and the change may be untracked.
- **Mitigated** — a control is present and covered by a local proof script or a strong
  static argument; still not a remote verification.
- **Residual** — accepted, architectural or deployment-dependent; not a code defect proven
  here.
- **Process gap** — coverage, reproducibility or tooling, not an exploitable path by itself.

### 6.1 Cross-tenant

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R1 | A console account that is not a member of a project reads or mutates that project's VCS installations, repositories and deployments. | **Fixed / unverified** | `vcs::authorize` now calls `console_proof` + `GRANTED` with `vcs.read`/`vcs.write` and returns `project_not_found` for a foreign account (`vcs.rs:386-470`). The security review's Finding 1 described the earlier `console_proof`-only branch. `vcs-proof.mjs` has `cross_project_installation_denied` and `vcs_project_membership_and_permissions_required`, but the proof was not run here. |
| R2 | A new or edited SQL statement omits `project_id` or the grant predicate, producing a cross-tenant read/write. | **Residual (architectural)** | There is no row-level security; isolation is the `project_id` predicate in every source and subquery. The single `GRANTED` string (`project.rs:42-72`) is reused, which reduces drift, but a module that hand-writes SQL can still miss it. The security review's cross-tenant audit found no path outside VCS, but it did not cover every module. |
| R3 | Avatar objects share the R2 namespace `_photos/{userId}` and `_photos_teams/{teamId}` without a project prefix. | **Residual (low)** | A collision needs the same user/team ID and the same random photo ID; `custom()` verifies the recorded size. This is a namespace observation, not a confirmed cross-tenant read (`security-review.md` cross-tenant audit). |
| R4 | An S3 or storage operation reads another project's object. | **Mitigated** | Bucket/object SQL includes `project_id`; the S3 credential project is the access key; copy sources are read through the same scope; R2 logical keys are random. `s3-gateway-proof.mjs` and `storage-acl-proof.mjs` cover cross-project denial. |

### 6.2 Privilege escalation

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R5 | A confirmed project member whose role was removed from `$permissions` still uses VCS. | **Fixed / unverified** | The session branch now carries the same `$permissions` `read("team:<teamId>/<role>")` predicate as `GRANTED` (`vcs.rs:480-500`), not just a role-name list. Review Finding 7. |
| R6 | A console developer uses **admin-mode** migrations for a project whose `migrations` service or REST API is disabled. | **Open (low)** | `migrations::Grant::authenticate` branches on `admin_mode` first and returns after `GRANTED`, so it never checks `rest_enabled` or `services.migrations` (`migrations.rs:142-190`); the non-admin branch goes through `require_project`, which does check. VCS re-checks in both branches (`vcs.rs:522-530`). A console owner can re-enable the service, so the impact is a policy bypass for a non-owner role, not a tenant escape. |
| R7 | A non-impersonator supplies `X-Appwrite-Impersonate-User-*` and reads another user's data. | **Mitigated / unverified** | `impersonator: true` is required; targeted mutations are refused with `user_impersonation_read_only`; server-side reads redact credentials; realtime re-resolves and closes on change (`architecture.md` §6.4). No dedicated proof script named for impersonation. |
| R8 | A Function/Site uses its ephemeral key outside its scopes, or reaches admin/project routes. | **Mitigated / unverified** | The grant is signed, scoped, project-bound and not admin-capable; `access.rs` rejects `account`/`targets` for keys; `RuntimeGateway` rejects `/v1/projects*`, admin mode, `CONNECT`, `Upgrade` and project mismatch (`compute_runtime/gateway.rs`). Covered by `compute-execution-proof.mjs` `runtime_gateway_denials`/`runtime_project_isolation`. |

### 6.3 SSRF and outbound fetch

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R9 | The screenshot route pivots into an internal network through the browser service's redirects or subresources. | **Residual** | The Worker now resolves the redirect chain itself with `public_url` on each hop and sends `allowRedirects: false` (`avatars/generated.rs:710-780`). The browser still loads subresources (images, CSS, frames) with its own network position; this repository cannot inspect them. Review Finding 4. **Deployment requirement:** the browser service must enforce the same private-address block. |
| R10 | A public hostname resolves to a private/metadata address at connect time (DNS rebinding). | **Residual** | Validation is syntactic (public suffix/labels); the Workers runtime resolves and connects in one step, so the code cannot pin the answer (`avatars/generated.rs` module note; `webhooks/url.rs`). Cloudflare normally blocks private-IP fetch destinations; self-hosted/Workers-for-Platforms runtimes may not. Review Finding 10. |
| R11 | A VCS provider redirect captures an installation/OAuth token or client secret. | **Fixed / unverified** | Provider API and token exchange use `RequestRedirect::Error` (`vcs.rs:1016`); receipts require `exp`/`iat` and a one-time nonce keyed by provider/project (`vcs.rs:2317-2370`). Review Finding 9. |
| R12 | A migration provider endpoint uses an IPv4-mapped IPv6 literal to reach loopback/metadata. | **Fixed / unverified (dormant)** | `public_host` strips brackets, parses the address and rejects `to_ipv4_mapped()` private/loopback/link-local (`migrations/providers.rs:343-390`). Provider outbound is disabled, so the path is dormant. Review Finding 12. |

### 6.4 Injection

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R13 | SQL injection through a dynamic identifier, `ORDER BY`, cursor or query operator. | **Mitigated / residual** | Values are bound (`D1Type`); identifiers are schema-validated (`valid_key`, `valid_id`); unsupported query features are rejected (`database_queries.rs`). Dynamic SQL still exists (`format!` with constants/`GRANTED`), so any new interpolation of a request value is a regression. No SQL-injection proof script exists. |
| R14 | Path traversal in static sites, storage keys, migration export names or build artifacts. | **Mitigated** | `site_paths.rs`/`static_sites.rs` reject `..` and normalize segments; R2 is flat and keys are random; migration export names are sanitized; build keys are random. Storage display names can contain `/`, `..` and bidi controls but cannot traverse a flat R2 namespace (`upload-security.md` #14). `static-sites-proof.mjs` `path_traversal_refused`. |
| R15 | Script execution through an uploaded/sanitized SVG or an avatar content-type confusion. | **Mitigated / unverified** | SVG allowlist sanitizer strips script/style/event/`href`/external `url(...)`; responses carry `Content-Security-Policy: default-src 'none'; sandbox` and `nosniff` (`avatars/generated.rs:485-490`). A parser differential is still possible. Review Finding 16. |
| R16 | CSV formula injection in a migration export. | **Mitigated** | Cells beginning with formula triggers are escaped; export is JSON/CSV only, no archive extraction (`migrations/transfer.rs`). Covered by `migrations-api-proof.mjs` export scenarios. |

### 6.5 Secret leakage

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R17 | Webhook logs expose a query-string token or a raw transport error. | **Fixed / unverified** | `printable_url` strips userinfo, query and fragment; transport failures are logged as `Transport error` (`webhooks/delivery.rs:98-160`, `:406`). The receiver's response body is still retained (bounded) in the log — a minor residual. Review Finding 8. |
| R18 | A response model returns a webhook secret, key secret, VCS token, file key or session secret. | **Mitigated** | Webhook `secret` is empty except create/rotate and `authPassword` is always empty (`webhooks.rs:80-81`, `:559`); VCS `installation_model` omits both tokens; project key secret is revealed only through the authorized path; file keys never enter the model. Covered by `webhooks-proof.mjs` and `storage-encryption-proof.mjs`. |
| R19 | Secrets or credentials reach Workers Logs, audit rows or error text. | **Residual** | `wrangler.toml` enables observability with `redact_query_string = true`; handlers avoid request bodies. Webhook response bodies and migration error strings can still carry third-party data; there is no immutable, redacted audit log. A console XSS would act with the console session: HttpOnly blocks direct cookie theft, not same-origin requests from the console app. The console app is out of scope, but its session is the admin credential. |
| R20 | The screenshot route returns internal hostnames/DNS/service detail in an error. | **Open (low)** | `screenshot_failed(&error.to_string())` and `the browser service answered <status>` are returned to the caller (`avatars/generated.rs:822-825`). Review Finding 19. Fix: fixed `avatar_remote_url_failed` message, log the detail server-side. |

### 6.6 Replay

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R21 | A captured webhook delivery is replayed to the receiver. | **Residual** | The signature is HMAC-SHA1 over `url + payload` with no timestamp, matching the reference (`webhooks/delivery.rs:108-129`). The `X-Appwrite-Webhook-Delivery-Id` is stable and lets a receiver dedupe, but the platform does not prevent replay. |
| R22 | A presigned S3 URL is replayed within its validity window. | **Residual** | Presigned URLs are bearer credentials until `X-Amz-Expires` (capped) and the key expiry; clock skew is 15 minutes. Scope and project binding still apply. |
| R23 | A captured JWT or session cookie is replayed. | **Residual** | JWT is capped at one hour, bound to the session owner, and rejected if the session is invalidated or the user is blocked; cookies are `HttpOnly`. The platform cannot revoke a JWT that has no session row until `exp`. |

### 6.7 Denial of service and cost

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R24 | A guest (or a low-privilege key) floods record writes, file uploads or function executions. | **Open (medium)** | `access.rs` permits guests for `DocumentsWrite`, `RowsWrite`, `FilesWrite` and `ExecutionsWrite` (`access.rs:397-412`); if a collection/bucket/function grants `any`/`guests`, the write proceeds. `records`, `storage` and `compute` do **not** call `account::abuse::Reservation` — only account/auth/teams/avatars/GraphQL/console do. The PHP reference's `guest-write-without-abuse-limit` Semgrep rule shows the intended control. Impact: D1/R2 growth, Worker invocations, provider spend. Mitigation until fixed: an edge/WAF rate-limit rule on guest-write paths. |
| R25 | Every authenticated `/v1/webhooks` request drains up to 50 deliveries × 15 s. | **Fixed / unverified** | The drain moved to the one-minute cron (`events.rs:54`); `webhooks/delivery.rs:190` is explicitly "the request path never sends webhooks", with a batch and wall-time budget. Review Finding 5. |
| R26 | The avatar endpoints are an open image proxy and decoder. | **Fixed / unverified** | Per-IP fixed-window quota on the fetching routes (`avatars/generated.rs:176`), 10 MB body, 5 redirects, pixel/memory caps. DNS/egress residual (R9/R10). Review Finding 17. |
| R27 | One D1 database, one Worker and whole-object buffering let one tenant degrade everyone. | **Residual (architectural)** | Single `PLATFORM` D1; hot tenant, large object, large archive or encrypted range can hit CPU/memory; the Worker is a modular monolith. Cron/queue recovery and GC reduce, not remove, the shared failure domain. |
| R28 | MQTT/Realtime connection or message floods exhaust a DO shard. | **Residual** | Per-user connection/subscription quotas and message rate limits exist (`mqtt/auth.rs`, `realtime.rs`); a hot project can still saturate its DO, and the 16 MQTT shards are shared across projects. |

### 6.8 Supply chain, build and deployment

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R29 | A dependency, Action or build input is compromised and ships code or exfiltrates secrets. | **Residual / mitigated** | `Cargo.lock` + `--locked --offline`; `npm ci`; Wrangler/worker-build pinned; Actions pinned to SHAs; OSV scanner, Trivy, Semgrep (PHP), CodeQL (JS). `build.rs` parses the PHP tree, so `app/config` is a build input. No worker-bundle signature or SBOM. |
| R30 | The reviewed bytes cannot be reproduced from a commit, and Rust has little SAST/DAST coverage. | **Process gap** | At snapshot, `HEAD` did not track `vcs.rs`, `s3/auth.rs` or `avatars/generated.rs`, and `HEAD`'s `lib.rs` did not reference them. Semgrep rules target PHP; CodeQL targets JavaScript; CI runs `cargo clippy`/tests but no Rust SAST, fuzzing or remote DAST. `rust-worker.yml` was untracked for part of the review. |
| R31 | The checked-in deployment config cannot deploy as-is, and defaults disable protections. | **Residual (deployment)** | `wrangler.toml` uses `-local` resource names and a zero D1 UUID, no route; `workers_dev=false`; `APP_STORAGE_ANTIVIRUS=disabled`; `APP_STORAGE_SIGNATURE=local`. A deployment that keeps these fails or runs without antivirus. |
| R32 | One instance key family protects every tenant; there is no KMS or per-tenant key. | **Residual (architectural)** | JWT, sealing and storage all derive from `_APP_OPENSSL_KEY_V*`; all tenants share the Worker secret set. Operator compromise or key loss is platform-wide. |

### 6.9 Upload and S3 follow-ups

These two rows are the security-relevant part of [`docs/upload-security.md`](upload-security.md);
that audit holds the full 20-finding inventory and the line evidence. They are not
re-derived here.

| ID | Risk | Status | Evidence and reasoning |
|---|---|---|---|
| R33 | A large headerless S3 request is fully buffered before SigV4 authentication. | **Open (high, availability)** | `s3.rs` reads `request.bytes()` before `session.authenticate()` and has no stream cap; a 100 MB body is materialized before the signature is checked (`upload-security.md` #1). Fix: check `Content-Length`, stream with a hard cap, authenticate before reading the body where the signature allows. |
| R34 | Upload content policy is bypassed or applied after bytes are stored: S3 skips `validateContent()`/SVG sanitization, SVG detection reads only the first 2 KB, multipart chunks are plaintext until finalize, and `_APP_STORAGE_LIMIT` is not read. | **Open (high/medium)** | `upload-security.md` #2, #3, #9, #11. The storage path has an allowlist sanitizer and CSP for delivered SVG, but the S3 path checks only the extension; multipart chunks are written before the key check; the 30 MB default is hard-coded. Fix: share one content-validation step across storage and S3, validate the whole SVG (not 2 KB), check the key before the first chunk, and read the configured limit. |

**Register counts:** 34 risks — 5 Open (R6, R20, R24, R33, R34), 1 Process gap (R30),
7 Fixed / unverified (R1, R5, R11, R12, R17, R25, R26), 13 Residual (R2, R3, R9, R10,
R19, R21, R22, R23, R27, R28, R29, R31, R32) and 8 Mitigated (R4, R7, R8, R13, R14,
R15, R16, R18). The authoritative classification is the Status column; a control can have
a residual tail even when its status is Fixed.

---

## 7. Status of `docs/security-review.md`

The review was written before a hardening pass. The table maps each of its 20 findings to
the bytes on disk at this snapshot. "Fixed" means the code contains a remediation; none of
these has been runtime-verified. This is a status map, not a re-review: the review remains
the evidence register for the original defect.

| # | Area | Review status | On-disk snapshot | Note |
|---|---|---|---|---|
| 1 | VCS `mode=admin` cross-tenant | Confirmed | **Fixed / unverified** | `authorize` now uses `GRANTED` + `vcs.read/write` and returns 404 for a foreign console account. |
| 2 | Storage placeholder master key | Confirmed | **Fixed / unverified** | `master_key_for` rejects `your-secret-key`, matching `auth_secrets::instance_key`. |
| 3 | S3 SigV4 raw/hex comparison | Confirmed | **Fixed / unverified** | HMAC is hex-encoded before the constant-time compare. |
| 4 | Screenshot browser SSRF | Confirmed (conditional) | **Partially fixed** | Worker resolves the redirect chain and sets `allowRedirects:false`; browser subresources/egress remain residual (R9). |
| 5 | Webhook drain in request path | Confirmed | **Fixed / unverified** | Drain moved to the cron; request path never sends. |
| 6 | Migration exports plaintext despite `encryption: true` | Confirmed | **Fixed / unverified** | `create_export_file` creates an envelope and records `encryption` accordingly; import opens the envelope. |
| 7 | VCS session skips project `$permissions` | Confirmed | **Fixed / unverified** | Session branch now carries the `read("team:<teamId>/<role>")` predicate. |
| 8 | Webhook logs retain query/transport error | Confirmed | **Fixed / unverified** | Query/fragment stripped; transport error is the fixed string `Transport error`; receiver body retained. |
| 9 | VCS provider redirects; receipt without `exp` | Confirmed | **Fixed / unverified** | `RequestRedirect::Error`; receipts require `exp`/`iat` and a nonce. |
| 10 | DNS answers not pinned | Conditional / hardening | **Residual** | No DNS pinning; runtime/browser egress policy is deployment-dependent (R10). |
| 11 | S3 unsigned payload; `host` not required | Confirmed | **Fixed / unverified** | `host` is required; `UNSIGNED-PAYLOAD` and `streaming-*` are refused for header-signed requests. |
| 12 | IPv4-mapped IPv6 migration host bypass | Confirmed | **Fixed / unverified (dormant)** | Brackets stripped, `to_ipv4_mapped()` rejected; providers disabled. |
| 13 | VCS OAuth redirect/state/PKCE | Confirmed | **Fixed / unverified** | Registered redirect, provider in the signed state, PKCE where supported. |
| 14 | VCS webhook body buffered before limit | Confirmed | **Fixed / unverified** | `read_limited_body` + `Content-Length` check before reading. |
| 15 | Webhook 3xx marked delivered | Confirmed | **Fixed / unverified** | `status >= 300` is a failure. |
| 16 | SVG responses lack restrictive CSP | Confirmed | **Fixed / unverified** | `Content-Security-Policy: default-src 'none'; sandbox` on SVG. |
| 17 | Public avatar fetches have no rate limit | Confirmed | **Fixed / unverified** | Per-IP fixed-window quota on the fetching routes. |
| 18 | Migration provider credentials in GET query | Confirmed | **Partially fixed / dormant** | POST paths use the body; report paths still read query values; provider outbound is disabled. |
| 19 | Screenshot errors return internal detail | Confirmed | **Open** | Raw fetch/browser error text and status are still returned (R20). |
| 20 | Migration import buffers before the 20 MB limit | Confirmed | **Fixed / unverified** | `read_object` checks `head.size()` before `get` and again before decrypt. |

**Interpretation.** Findings 1–3, 5–9, 11–17 and 20 should not be quoted as current
vulnerabilities. They are remediations awaiting runtime proof. Findings 4, 10 and 18 are
partly open but deployment/dormant. Finding 19 is the only review finding that is still an
open, unconditional code-level issue in the reviewed area.

The review's "Secret handling audit" and "Cross-tenant isolation audit" remain useful, but
their conclusions were drawn before the hardening pass; use §6 here for status.

`docs/security-verification.md` was not present at this snapshot. If it appears, it should
carry the proof IDs that move the "Fixed / unverified" rows to "Verified"; this document
does not pre-empt that evidence.

---

## 8. Confirmed gaps versus residual risk

### 8.1 Open code gaps

| ID | Gap | Severity | Why it is open | Next action |
|---|---|---|---|---|
| G1 | Guest-reachable record/file/function writes have no abuse or rate control (R24). | **Medium** (availability, cost) | `access.rs` admits guests for `DocumentsWrite`, `RowsWrite`, `FilesWrite`, `ExecutionsWrite`; `records`, `storage` and `compute` never reserve an abuse counter. The PHP reference enforces an `abuse` label for these scopes. | Add a project/IP fixed-window reservation on guest-write paths, or require an edge rate-limit rule before exposing such a project. Add a proof scenario that a guest write is throttled. |
| G2 | Admin-mode migrations routes ignore the project's `migrations` service flag and `rest_enabled` (R6). | **Low** (intra-tenant policy) | `migrations::Grant::authenticate` returns after `GRANTED` when `admin_mode` is set; VCS has `disabled_response` in both branches. | Reuse the VCS `disabled_response` pattern; add a negative test with a developer role, `mode=admin`, and a disabled service. |
| G3 | Screenshot failures return internal fetch/browser detail (R20). | **Low** (information disclosure) | `screenshot_failed(&error.to_string())` and the status string reach the caller. | Return a fixed `avatar_remote_url_failed` message; log the detail. |
| G6 | The S3 gateway buffers the request body before authenticating it (R33). | **High** (availability) | `s3.rs` reads `request.bytes()` before `session.authenticate()`; there is no `Content-Length` or stream cap. | Authenticate the headers first where possible, then stream the body with a hard cap; add a headerless-large-body proof. See `upload-security.md` #1. |
| G7 | The S3/upload content policy is bypassed or applied after storage: S3 skips SVG sanitization, SVG detection reads 2 KB, multipart chunks are plaintext until finalize, and `_APP_STORAGE_LIMIT` is ignored (R34). | **High/Medium** (integrity, confidentiality, cost) | `upload-security.md` #2, #3, #9, #11; the storage path has the sanitizer, the S3 path only checks the extension; multipart writes chunks before the key check; the 30 MB default is hard-coded. | One shared `validateContent()` for storage and S3; validate the whole SVG; check the key before the first chunk; read the configured limit. |

### 8.2 Process gaps

| ID | Gap | Why it matters | Next action |
|---|---|---|---|
| G4 | The reviewed Worker cannot be reproduced from `HEAD`: `vcs.rs`, `s3/auth.rs` and `avatars/generated.rs` were untracked, and `HEAD`'s `lib.rs` did not reference them. | A security review, CI run or deploy cannot be tied to a commit; a regression can hide in an untracked file. | Commit or stash the working tree, tag the reviewed commit, and make CI build that exact commit. Re-run the review on the tagged tree. |
| G5 | Rust has no SAST/DAST/fuzz coverage; the Semgrep corpus is PHP-only and CodeQL is JavaScript-only. | Parser bugs (S3 XML, MQTT packet, multipart, image), access-control drift and unsafe crypto use are found by review only. | Add `cargo clippy -D warnings`, `cargo audit`/OSV for the Rust lockfile, and targeted fuzz targets; add Rust Semgrep rules for `access::require`/`GRANTED` usage and outbound `Fetch`. |

### 8.3 Remediated but unverified

These are the security-review findings whose code changed. They stay in this class until a
proof runs against the exact commit:

| ID | Control | Proof that should close it |
|---|---|---|
| R1 | VCS admin `GRANTED` | `vcs-proof.mjs` `cross_project_installation_denied`, plus a foreign-console-user HTTP case |
| R5 | VCS session `$permissions` | same proof, role removed from `$permissions` |
| R11 | VCS provider redirect/receipt | a redirect test with `RequestRedirect::Error`; receipt without `exp` rejected |
| R12 | IPv4-mapped migration host | provider host unit test (dormant until outbound is enabled) |
| R17 | Webhook log redaction | `webhooks-proof.mjs` `transport_error_redacted`, `secrets_not_logged` |
| R25 | Webhook drain in cron | a cron tick with a stalled receiver that does not block an API request |
| R26 | Avatar quota | `avatars-proof.mjs` rate-limit scenario (if present) |

### 8.4 Residual and deployment-dependent

| ID | Residual | Depends on |
|---|---|---|
| R2 | Hand-written SQL is the tenant boundary (no RLS). | Every module and subquery; code review |
| R3 | Shared avatar R2 namespace. | Random photo IDs + size check |
| R9 | Browser-service redirects/subresources. | `_APP_BROWSER_HOST` egress policy |
| R10 | DNS rebinding. | Runtime private-IP blocking / resolver |
| R19 | Logs, audit retention, console XSS. | Observability config, operator, console app |
| R21 | Webhook replay. | Receiver dedupe by delivery ID |
| R22 | S3 presigned replay. | URL expiry, key revocation |
| R23 | JWT replay. | One-hour cap, session invalidation |
| R27 | Single D1 / shared Worker / body buffering. | Capacity planning, edge limits |
| R28 | MQTT/Realtime shard saturation. | Per-project usage, shard count |
| R29 | Supply-chain/build provenance. | Lockfiles, pins, review, bundle signing |
| R31 | Deployment defaults: antivirus off, local config, MQTT TCP TLS, provider outbound. | `wrangler.toml` and the deployment runbook |
| R32 | Key management and operator compromise: one instance key, no KMS or escrow; the operator reads every tenant. | Cloudflare IAM, key custody, audit, least privilege |

### 8.5 Mitigated with evidence

R4 (storage/S3 cross-project), R7 (impersonation), R8 (runtime key/gateway), R13 (SQL
identifier handling), R14 (path traversal), R15 (SVG/CSP), R16 (CSV formula), R18
(response masking). "Evidence" means a local proof script or a direct static control, not
a production test.

---

## 9. Security invariants

An invariant is a property that must hold for every deploy. The test column names the
existing local proof or the gap. Proof scripts live in
`crates/fullboard/migration/fixtures/` and run against a Miniflare bundle; they were not
run for this document.

| ID | Invariant | Enforced by | How it is tested | Status |
|---|---|---|---|---|
| I1 | Every tenant-scoped read/write is constrained by `project_id` and a grant predicate. | SQL in each module; `project::GRANTED` (`project.rs:42-72`) | `access-proof.mjs` cross-project denial; `storage-acl-proof.mjs`; `migrations-api-proof.mjs` `ownership_and_isolation`; `graphql-proof.mjs` `project_isolation`; `vcs-proof.mjs` `cross_project_installation_denied` | Holds by inspection; no exhaustive SQL test |
| I2 | Console/admin access requires a console session **and** confirmed membership **and** the role/`$permissions` grant. | `console_proof` + `GRANTED` (`project.rs`; `vcs.rs:386-470`; `migrations.rs:142-190`; `reviews.rs:234-270`) | `console-admin-proof.mjs` `console_denials`; `vcs-proof.mjs` membership scenario | Holds; VCS was the exception (R1) |
| I3 | A standard project key is bound to one project, requires the matching header, refuses expiry, and cannot claim `account`/`targets`. | `access.rs` `resolve_key`/key branch | `access-proof.mjs` key lifecycle, scope denial, cross-project denial, expired key | Holds |
| I4 | An ephemeral/dynamic grant is signature-verified before the key row, project-bound, and not admin-capable. | `access.rs` `resolve_key`; `project/keys.rs` `accept`; `RuntimeGateway` | `access-proof.mjs` ephemeral delegation; `compute-execution-proof.mjs` gateway denials | Holds |
| I5 | A JWT is HS256 only, has no `kid`, carries an expiry derived from `exp`/`iat` within a one-hour cap (optional `nbf`), is project-bound, and cannot be combined with a cookie. | `jwt.rs` `verify`; `access.rs` `jwt_claims`; `session.rs` `resolve_jwt` | `access-proof.mjs` JWT/session invalidation scenarios | Holds; no dedicated JWT unit test |
| I6 | A session secret is stored as a digest and compared in constant time; blocked, reset-required, expired and under-MFA sessions are refused. | `session.rs:83-113`; `access.rs:432-441` | `access-proof.mjs` session removal/block/reset/MFA | Holds |
| I7 | No secret is returned in a response model except the documented create/rotate or authorized reveal. | `webhooks.rs:80-81`; `vcs.rs` `installation_model`; `project/keys.rs:110-145`; storage envelope | `webhooks-proof.mjs`; `storage-encryption-proof.mjs`; `storage-tokens-proof.mjs` `secret_never_persisted` | Holds |
| I8 | No secret is written to a log or error body. | `webhooks/delivery.rs:98-160`; `http.rs:56-72`; `wrangler.toml` `redact_query_string` | `webhooks-proof.mjs` `transport_error_redacted`, `secrets_not_logged`; screenshot exception R20 | **Exception:** R20 |
| I9 | Every webhook delivery is signed over `url + body` with the sealed secret; the secret is not returned on list/get. | `webhooks/delivery.rs:108-129`; `webhooks.rs` | `webhooks-proof.mjs` signature/rotation tests | Holds; no timestamp (R21) |
| I10 | Every VCS provider webhook is signature-verified before a D1 write; a cross-project event is refused. | `vcs.rs` provider verifiers; `vcs-proof.mjs` | `vcs-proof.mjs` GitHub/GitLab/Gitea/Bitbucket/Origin/Entire; `webhook_cross_project_isolation` | Holds |
| I11 | S3 SigV4 compares the correct representation, requires `host` and a payload hash, enforces key scopes/expiry, and caps presigned validity. | `s3/auth.rs:133`, `:163`, `:268-309` | `s3-gateway-proof.mjs` create/put/get/range/head/list | **Partial:** signature rules hold; the body is read before authentication (R33) |
| I12 | Encrypted storage uses a per-file key, segmented AES-256-GCM with AAD, and fails closed on a missing/placeholder instance key. | `storage/files/encryption.rs:95-105`, `:160-180` | `storage-encryption-proof.mjs` `placeholder_key_rejected`, `encrypted_ranges_are_plaintext`, `policy_change_keeps_old_objects` | **Partial:** final object encrypted; multipart chunks precede the key check (R34) |
| I13 | File access is authorized by bucket/file ACL or a valid, unexpired, unrevoked, project-bound token; the token secret is never persisted in clear. | `storage/files/delivery.rs`; `storage/tokens.rs` | `storage-acl-proof.mjs`; `storage-tokens-proof.mjs` | Holds |
| I14 | Function/Site code runs with a scoped env, sanitized headers/cookies, an ephemeral key and a gateway that denies admin/projects/other-project/CONNECT/Upgrade. | `compute_runtime.rs:269-310`; `compute_runtime/gateway.rs` | `compute-execution-proof.mjs` `runtime_gateway_denials`, `runtime_project_isolation` | Holds |
| I15 | Every outbound fetch targets a public destination; redirects are revalidated or refused; bodies/time are bounded. | `avatars/generated.rs` `public_url`; `webhooks/url.rs`; `migrations/providers.rs` `public_host`; `vcs.rs:1016` | `avatars-proof.mjs` redirect/private-IP cases; `webhooks-proof.mjs`; `migrations-api-proof.mjs` | Holds; DNS pinning residual (R10) |
| I16 | A disallowed browser origin is rejected before dispatch; CORS never reflects an arbitrary origin with credentials; malformed authorities are refused. | `cors.rs:27-62`; `lib.rs:90-100`; `origin.rs` | `origin-proof.mjs`; `http-core-proof.mjs` `origin_denied_error_keeps_cors` | Holds |
| I17 | Realtime/MQTT subscriptions are project-scoped, guest policy is enforced, quotas apply, and session revocation closes the socket. | `realtime.rs:392-460`, `:796-900`; `mqtt/auth.rs`; `mqtt/subscriptions.rs` | `realtime-edges-proof.mjs`; `presences-mqtt-proof.mjs` | Holds |
| I18 | A static-site path cannot escape the deployment root, and another project's deployment is not served. | `static_sites.rs:193-212`; `site_paths.rs` | `static-sites-proof.mjs` `path_traversal_refused`, `cross_project_denial` | Holds |
| I19 | A custom hostname is served only after domain disposition and ownership proof (DNS TXT/CNAME, optional claim). | `project/proxy/*` | No dedicated proof script named; static review + Cloudflare reconciliation | **Unverified** |
| I20 | Guest-reachable writes are rate-limited so one caller cannot exhaust platform capacity. | `account/abuse.rs` for auth/avatars/GraphQL/console; **absent** in `records`/`storage`/`compute` | No test; the gap is R24 | **Does not hold** |
| I21 | A project's disabled service/protocol is refused on every route, including admin and key paths. | `access.rs` `project_enabled`; VCS `disabled_response`; **missing** in admin-mode migrations | `access-proof.mjs` service/protocol scenarios; no admin-migrations test | **Partial** (R6) |
| I22 | Security-relevant admin actions are attributable after the fact. | `platform_outbox.actor_id`/`audit_event` with seven-day retention | No immutable audit test; retention is a cron | **Partial** (R19) |

**Invariant counts:** 22 invariants — 15 hold by inspection or local proof, 5 are partial
(I8, I11, I12, I21, I22), 1 is unverified (I19), and 1 does not hold (I20).

---

## 10. Verification plan and unverified claims

### 10.1 Explicitly unverified

Everything in this list is a claim this document makes from source, not from execution:

- Any HTTP status, header, body or timing behaviour.
- Any Cloudflare edge behaviour: private-IP fetch blocking, DNS resolution, TLS, WAF,
  Workers Logs redaction, queue/DO limits.
- Any browser-service behaviour.
- Any provider behaviour (GitHub, GitLab, Gitea, Bitbucket, Origin, Entire, SMTP,
  embedding, Cloudflare API).
- Any Miniflare proof result. The scripts exist; they were not run.
- Any build/compile claim. The working tree changed during the review and was not compiled
  to completion.
- Any capacity, cost or SLO number.
- The upload/S3 details in R33–R34 are taken from [`docs/upload-security.md`](upload-security.md);
  only the S3 body-before-auth ordering and the missing `_APP_STORAGE_LIMIT` read were
  independently re-checked here.

### 10.2 Local checks that should be run against the frozen commit

These are local only; they do not contact a remote service.

```sh
# Compile and lint the exact reviewed commit
cargo +1.99.1 check --locked --offline -p fullboard-worker
cargo +1.99.1 clippy --locked --offline -p fullboard-worker -- -D warnings

# Foundation unit tests
cargo test --locked --offline -p utopia-auth -p utopia-validators -p utopia-image \
  -p utopia-locale -p utopia-emails -p utopia-domains -p utopia-dsn \
  -p utopia-user-agent -p php-std

# Build the bundle and apply migrations to a temporary local D1
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
npx wrangler d1 migrations apply PLATFORM --local

# Security-relevant local proofs (each needs its own state directory)
node crates/fullboard/migration/fixtures/access-proof.mjs build /tmp/fb-access
node crates/fullboard/migration/fixtures/console-admin-proof.mjs build /tmp/fb-console
node crates/fullboard/migration/fixtures/vcs-proof.mjs build /tmp/fb-vcs
node crates/fullboard/migration/fixtures/webhooks-proof.mjs build /tmp/fb-webhooks
node crates/fullboard/migration/fixtures/s3-gateway-proof.mjs build /tmp/fb-s3
node crates/fullboard/migration/fixtures/storage-acl-proof.mjs build /tmp/fb-acl
node crates/fullboard/migration/fixtures/storage-tokens-proof.mjs build /tmp/fb-tokens
node crates/fullboard/migration/fixtures/storage-encryption-proof.mjs build /tmp/fb-enc
node crates/fullboard/migration/fixtures/storage-upload-policy-proof.mjs build /tmp/fb-upload
node crates/fullboard/migration/fixtures/storage-compression-proof.mjs build /tmp/fb-compress
node crates/fullboard/migration/fixtures/avatars-proof.mjs build /tmp/fb-avatars
node crates/fullboard/migration/fixtures/origin-proof.mjs build /tmp/fb-origin
node crates/fullboard/migration/fixtures/migrations-api-proof.mjs build /tmp/fb-migrations
node crates/fullboard/migration/fixtures/compute-execution-proof.mjs build /tmp/fb-compute
node crates/fullboard/migration/fixtures/realtime-edges-proof.mjs build /tmp/fb-realtime
node crates/fullboard/migration/fixtures/presences-mqtt-proof.mjs build /tmp/fb-mqtt
node crates/fullboard/migration/fixtures/static-sites-proof.mjs build /tmp/fb-sites
node crates/fullboard/migration/fixtures/http-core-proof.mjs build /tmp/fb-http
node crates/fullboard/migration/fixtures/graphql-proof.mjs build /tmp/fb-graphql
```

A proof script passing locally does not prove the deployed edge behaviour; it proves the
Worker logic under Miniflare. The browser service, DNS, TLS and Cloudflare API remain
deployment tests.

### 10.3 Re-review triggers

Re-open this threat model when any of the following lands:

- A new module, route family, credential type or scope.
- A new SQL statement that interpolates an identifier, table or `ORDER BY`.
- A new outbound `Fetch`, DNS lookup or redirect policy.
- A change to `project::GRANTED`, `access::require*`, `console_proof` or session/JWT
  verification.
- A change to storage encryption, key derivation or envelope metadata.
- Enabling migration provider outbound, MQTT-over-TCP, antivirus, or a new VCS provider.
- A new Durable Object class, queue consumer or cron task that touches tenant data.
- A new dependency, GitHub Action, Wrangler/worker-build pin or CI workflow.
- A deployment that turns off `_APP_OPTIONS_ABUSE`, `redact_query_string` or HTTPS.

---

## 11. Document control

- **Author:** security review of the Rust/Cloudflare target, 2026-11-24.
- **Change rule:** this document records the working tree at the snapshot above. When the
  tree is frozen, replace the snapshot paragraph with the commit hash and move
  "Fixed / unverified" rows only on evidence from `docs/security-verification.md`.
- **No code/config change:** this file is the only artifact created.