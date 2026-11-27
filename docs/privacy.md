# Privacy and PII handling audit — Rust Worker (Cloudflare)

| | |
|---|---|
| Scope | `crates/fullboard/worker` (D1 `PLATFORM`, R2 `FILES`/`FUNCTIONS`/`SITES`/`BUILDS`/`AVATARS`, queue, Cron, Durable Objects) |
| Snapshot | Working tree at 2026-11-24, branch `work/migration-rust-cloudflare` |
| Method | Static, read-only review of all 123 migrations and all 273 Rust files (110,280 lines) at inspection time; no code, config, migration, RFC or existing document changed |
| Audience | Privacy owner, operator, reviewer |
| Companion | [`docs/retention.md`](retention.md) (what is kept and for how long), [`docs/data-model.md`](data-model.md) (schema), [`docs/security-review.md`](security-review.md) (security flaws), [`docs/operations.md`](operations.md) §3 (backups and time travel) |
| Status | **Code-level only.** No request, deployment, D1 export, R2 listing or provider flow was executed. Counts are static, not runtime measurements. |

This document covers **what personal data exists, where it goes, who can read it, and what is
masked, redacted, encrypted or excluded**. Lawful basis, consent, notices, data-processing
agreements and cross-border transfer analysis are **out of scope** by instruction; only data
minimization, purpose limitation and operator access to secrets are assessed.

## 1. Executive summary

Counts, all static and reproducible from the tree:

| Metric | Count | Basis |
|---|---:|---|
| Migration files | 123 | `crates/fullboard/worker/migrations/*.sql`, at inspection |
| Ordinary D1 tables (live) | ≈148 | 146 in `docs/retention.md` §1 plus two tables added by `0132`/`0138` |
| D1 tables holding personal data or a copy | **52** | Appendix A |
| D1 tables holding credentials or access material | **25** | Appendix B (overlaps the 52) |
| R2 buckets | 5 | `wrangler.toml` |
| R2 object families carrying personal data | **6** | §2.3 |
| Audit/event producers | **151** textual sites | 111 `INSERT INTO platform_outbox` in Rust + 40 in migration triggers; some triggers are re-created, so the live count is lower |
| Worker log call sites | **104** | `console_log!` / `console_warn!` / `console_error!` |
| Distinct PII exposure channels | **9** | §3 |
| Responses using an explicit private helper | 135 | `private_json(...)` call sites |
| Responses using the plain JSON helper | 108 | `http::json_response(...)` call sites |
| Explicit `Cache-Control` assignments | 32 | `no-store` / private directives |

**Verdict.** The Worker is strong on *credential sealing*: API keys, webhook secrets, OAuth2
client secrets, VCS installation tokens, TOTP seeds, recovery codes, e-mail token links and
session provider credentials are envelope-encrypted with per-record AAD, and several sensitive
fields are suppressed on impersonation. It is weak on *classification and minimization*:
personal data is copied into a single event journal that fans out to webhooks, functions and
realtime; an admin-scoped read returns password hashes and third-party OAuth tokens; SMTP/LDAP
passwords and monitor credentials sit in clear in D1; request query strings and user agents land
in readable logs; and there is no self-service account export. Deletion removes the account row
but broadcasts the profile to every subscribed webhook and leaves device metadata, avatar bytes,
cache copies and backups behind.

The ten most damaging items are P-01 through P-10 in §5. The top 15 ranked risks are in §9.

## 2. Data inventory

### 2.1 Personal-data fields and their copies

| Data type | Primary storage | Duplicated / derived copies |
|---|---|---|
| **E-mail** | `platform_users.email`; `platform_users.account_profile.$.email` | `account_profile.$.targets[].identifier`; `platform_identity_email_owners`; `platform_legacy_identity_emails`; `platform_identities.provider_email`; `platform_identity_email_conflicts`; `platform_account_tokens.destination`; `platform_mfa_challenges.destination`; `platform_team_invite_mail.destination`; `platform_messaging_delivery_recipients.destination`; `platform_users_search` FTS; every `platform_outbox.payload` for `users.*`; `platform_webhook_deliveries.payload`; `platform_function_event_payloads.body`; `platform_site_logs.requestPath` and function logs when a query carries an address |
| **Phone** | `platform_users.account_profile.$.phone` | `targets[].identifier`; `platform_users_search`; `platform_mfa_challenges.destination`; `platform_messaging_delivery_recipients.destination`; event copies (same as e-mail) |
| **Name** | `platform_users.account_profile.$.name` | `platform_users_search`; membership models (`userName`, copied into membership events); `platform_team_invite_mail` encrypted content; `platform_monitor_alerts.acknowledged_by_name`; `platform_review_learnings.author`; `platform_team_invite_mail` recipient name in the mail body |
| **Client IP** | `platform_sessions.response.$.ip` | `platform_auth_devices.client_metadata.$.ip`; `platform_site_logs` `x-appwrite-client-ip` header; `platform_auth_attempts.subject` (unsalted SHA-256, enumerable); session `create`/`update` events |
| **User agent** | `platform_auth_devices.client_metadata.$.userAgent` | `platform_site_logs.requestHeaders` (`agent`); `platform_function_executions.requestHeaders` (`agent`) |
| **Country / device / client** | `platform_sessions.response.$.countryCode`, `.os*`, `.client*`, `.device*` | `platform_auth_devices.client_metadata.$.countryCode`; event copies |
| **Password hash and parameters** | `platform_users.password_hash`, `.password_algorithm`, `.password_options`, `.password_history` | Returned by the admin user model only (`USER_MODEL`); **not** in account profile, outbox, realtime or webhook payloads |
| **Session and API tokens** | `platform_project_keys.secret_digest` + sealed secret; `platform_sessions.secret_digest` + sealed `provider_credentials`; `platform_file_tokens` (signed JWT issued at read); `platform_session_refresh.nonce` | Secrets are not copied into events; the *models* returned by API and events carry a blank `secret` except create/reveal paths |
| **OAuth identity** | `platform_identities` (`provider`, `provider_uid`, `provider_email`, sealed `credentials`, `metadata`) | `platform_oauth2_flows`, `platform_oauth2_login_proofs`; provider access/refresh/id tokens are read out into session and identity API models |
| **Push / device target** | `platform_users.account_profile.$.targets[]` (`identifier` is an APNS/FCM/WebPush token; `providerId`, `providerType`, `bundleId`, `environment`) | Every `users.*` event payload, every webhook delivery and every function event payload; admin `/v1/users` and `/v1/users/{id}/targets` |
| **Provider credentials** | `platform_webhooks.secret`/`http_pass`, `platform_vcs_installations.access_token`/`refresh_token`, `platform_messaging_provider_catalog.sealed_credentials`, `platform_compute_variables.sealed`, `platform_project_oauth2.sealed_settings` — all sealed | `platform_projects.project_metadata` holds **plaintext** SMTP password and LDAP `bindPassword`; `platform_project_transfers.secret` is **plaintext**; `platform_vcs_pkce.verifier` is **plaintext** |
| **File and media metadata** | `platform_storage_files.response` (`name`, `folder`, `key`, `signature`, `mimeType`, sizes, permissions); `platform_user_photos`/`platform_team_photos`; `platform_videos`, captions, timelines, renditions | File name is returned to every caller with bucket read; not placed in the R2 key or R2 custom metadata (good) |
| **Free-form personal content** | `platform_users.prefs` and `account_profile` (64 KB), `platform_messaging_messages.data`/`description` (subject, HTML, SMS, push title/body), `platform_notifications.title`/`body`, `platform_schedules.data`, `platform_review_reviews.summary`/`walkthrough`, monitor `headers`/`body`, user records in `platform_data_records` | Every copy above plus `platform_list_cache.documents` (24 h max) and migration exports |

### 2.2 D1 tables by family

| Family | Representative tables | Why it is personal |
|---|---|---|
| Account identity | `platform_users`, `platform_legacy_identity_emails`, `platform_identities`, `platform_identity_email_owners`, `platform_identity_email_conflicts`, `platform_memberships`, `platform_user_photos`, `platform_team_photos` | contact data, OAuth identity, photo |
| Authentication | `platform_sessions`, `platform_auth_devices`, `platform_auth_attempts`, `platform_account_tokens`, `platform_mfa`, `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_challenges`, `platform_passkey_handles`, `platform_passkey_tokens`, `platform_session_refresh`, `platform_jwt_session_owners` | IP, UA, country, device, recovery material, token destinations |
| OAuth / OIDC | `platform_oauth2_flows`, `platform_oauth2_login_proofs`, `platform_project_oauth2` | user-bound state and provider secrets |
| Provider credentials | `platform_project_keys`, `platform_vcs_installations`, `platform_vcs_pkce`, `platform_messaging_provider_catalog`, `platform_compute_variables`, `platform_webhooks`, `platform_project_transfers` | project/provider takeover material |
| Event/journal copies | `platform_outbox`, `platform_webhook_deliveries`, `platform_function_event_payloads`, `platform_presences` | full profile, session IP, record bodies |
| Logs and caches | `platform_site_logs`, `platform_function_executions`, `platform_list_cache` | IP, UA, query strings, cached documents |
| Messaging | `platform_messaging_messages`, `_message_search`, `platform_messaging_subscribers`, `platform_messaging_delivery_recipients`, `platform_messaging_target_sessions`, `platform_mqtt_connections`, `_rates`, `_cursors` | address, message content, push token mapping, user/broker identifiers |
| Files / video | `platform_storage_files`, `platform_file_tokens`, `platform_videos`, `platform_video_captions`, `platform_video_timelines`, `platform_video_renditions` | file names, captions, media |
| VCS / reviews / monitors | `platform_vcs_jobs`, `platform_review_installations`, `platform_review_reviews`, `platform_review_learnings`, `platform_review_events`, `platform_review_usage`, `platform_monitors`, `platform_monitor_alerts` | third-party author e-mails/logins, acknowledged-by names, probe credentials |
| Tenant config / usage | `platform_projects`, `platform_proxy_hostnames`, `platform_migrations`, `platform_usage_events`, `platform_usage_gauges` | SMTP/LDAP credentials, requester ID, export config, IP/geo dimensions |
| Team and schedule | `platform_team_invite_mail`, `platform_schedules`, `platform_notifications` | recipient address, message content, alert text |

Appendix A enumerates all 52 tables; Appendix B enumerates the 25 credential stores.

### 2.3 R2 object families

| Bucket | Key pattern | Personal data | Encrypted by the Worker? |
|---|---|---|---|
| `FILES` | `fullboard/files/{random}` | user file bytes, name kept in D1 | per-file AES-256-GCM when the bucket policy enables it — default `encryption: true` |
| `FILES` | `fullboard/migrations/{fileId}` → now `{project}/migrations/{fileId}` | decrypted collection export (see P-11) | only when `_APP_OPENSSL_KEY_V*` is configured |
| `AVATARS` (fallback `FILES`) | `{project}/avatars/users/{userId}/{photoId}`, `{project}/avatars/teams/{teamId}/{photoId}` | profile photo bytes, user/team ID in the key | **no** |
| `FUNCTIONS` | `function-execution-inputs/{project}/{execution}.json` | request body, cookies, authorization header, event payload | **no** (see P-03) |
| `FILES` | `videos/{project}/...` | video, rendition, caption, thumbnail and sprite bytes | policy-dependent |
| `BUILDS` / `SITES` / `FILES` | `compute-source/...`, `native-.../{digest}`, site assets | source archives, built bundles (can contain secrets/PII in code/config) | **no** |

The remaining object families (health probes, build manifests) carry no personal data.

### 2.4 Logs

| Log | Content | Personal data | Persistence |
|---|---|---|---|
| `platform_site_logs` | method, `requestPath` **including query string**, `content-type`/`agent`/`content-length`/`host`, `x-appwrite-client-ip`, status, duration | IP, UA, all query values (tokens, e-mails, search terms) | 14 days default, capped sweep |
| `platform_function_executions` | same shape for HTTP-triggered executions; `logs`/`errors` hold function stdout/stderr, visible to API keys and masked for members | IP header not added here, but UA + query values + user output | 14 days default, capped sweep |
| `platform_webhooks.logs` | printable URL, status, **response body up to 10 000 chars**, transport error | receiver-controlled; can echo the event payload | overwritten on the next failure, otherwise indefinite |
| Worker logs/traces | 104 `console_*` sites; query strings stripped by `wrangler.toml`; invocation logs and 10 % traces persisted | error text only; no request bodies or headers are logged by the Worker | Cloudflare plan retention (`persist = true`), no Logpush |
| D1 time travel / operator dumps | every row above | everything | operator-defined, typically 30 days for D1 time travel |

## 3. Exposure channels

| # | Channel | What leaves the database | Reader / recipient | Controls present |
|---:|---|---|---|---|
| 1 | REST/GraphQL responses | profile, sessions, identities, user hashes, file lists, logs, monitors, usage | project key, project member, impersonating console admin | scope check, `private_json` on most sensitive routes; exceptions P-01/P-02/P-12 |
| 2 | `platform_outbox` | the same public model that was returned by the write endpoint, including full profile and session IP | realtime clients, webhook/function fan-out, audit readers (no API) | one payload per event, no per-consumer projection (P-04) |
| 3 | Webhook deliveries | the outbox payload, HMAC-signed, to any project-configured URL | external receiver | sealed signing key; URL validation; 7-day/30-day retention |
| 4 | Function event payloads and inputs | event body or HTTP body + **all non-`x-appwrite-*` headers**, in D1 and R2 | function runtime and its owner | sealed variables; no encryption of the input object (P-03) |
| 5 | Realtime | event payload after ACL filtering; credential fields removed for `users.*`/`teams.*`; membership PII filtered by policy | subscribed project members | `remove_identity_credentials`, permission ACL, policy flags |
| 6 | Worker logs/traces | route, method, status, request ID, error text; query string redacted | Cloudflare account/observability user | runtime query redaction; helper module not wired (P-20) |
| 7 | `platform_list_cache` | list response documents, including personal fields in user collections | any caller whose key matches | key includes project/roles/privilege/query/schema; encrypted attributes excluded; stale after delete (P-23) |
| 8 | Migration exports | decrypted collection rows, including field-encrypted attributes | actor and anyone who can read the file under the bucket policy | file permission `read:user:{actor}`; storage envelope if key; 7-day sweep |
| 9 | Processor hand-offs | e-mail addresses and content to the `AUTH_EMAIL` binding; SMS/push destinations and content to providers; repo content and tokens to VCS providers; reports/source to the review service; function input to the executor | Cloudflare Email Sending, APNS/FCM/SMTP, GitHub/GitLab/Gitea/Bitbucket/Origin/Entire, review service, compute executor | no data-processing metadata in the Worker; see §8 |

## 4. Findings

Severity: **High** = direct credential/PII disclosure or erasure failure with realistic
preconditions; **Medium** = exposure limited by privilege, retention or configuration;
**Low** = hardening and metadata leaks.

### P-01 — High — Admin user reads return password hashes and hash options

- **Data:** `platform_users.password_hash`, `password_algorithm`, `password_options`
  (algorithm, salt/params), for every user in the list or get response.
- **Flow:** `GET /v1/users`, `GET /v1/users/{id}`, user create/update/security responses when
  authenticated by an API key. `USER_MODEL` unconditionally substitutes the hash into the
  public `password` field (`src/account/users.rs:28-31`, `:170-175`); only an impersonating
  console session gets `REDACTED_MODEL` (`:126-130`).
- **Impact:** one `users.read` key exfiltrates every hash in a page (default page 100). Argon2
  hashes are slow to crack but not uncrackable; md5/sha/phpass imported users are trivially
  reversible. The same response is not cached by the Worker, but is logged by any client that
  records API responses.
- **Fix:** remove hash material from the user model by default. If the reference compatibility
  must stay, gate it behind a distinct `users.credentials.read` scope, require an explicit
  query/header opt-in, return `hashOptions` only when the hash is returned, and never include
  hashes in list responses. Add a response-redaction test that greps for `$argon2`/`$2y$`/hex
  of known fixtures.
- **Status (2026-11-27):** the redaction that followed this finding (an always-empty
  `password`/`hash`/`hashOptions`) was reverted by owner decision 2 in
  [product-decisions.md](product-decisions.md): the candidate now sends the credential fields
  like the reference — to every project key and to console members (all hold `users.write`),
  hidden for an impersonator's discovery read and under impersonation
  (`app/controllers/shared/api.php:366-394`, `src/Appwrite/Utopia/Response.php:680-682`).
  `hashOptions` carries the options each reference hash constructor stores, `type` included
  (`crates/extension/src/auth/hashes.rs`). Code: `src/account/users.rs` (`USER_MODEL`,
  `REDACTED_MODEL`), `src/account/password.rs` (`current_options`), `src/account/users/create.rs`
  (`hash_options`). Proof: `fixtures/users-admin-proof.mjs` (`credentialUser`). The risk above
  is now accepted as reference behaviour.

### P-02 — High — Provider OAuth tokens are returned for other users

- **Data:** `providerAccessToken`, `providerRefreshToken`, `providerIdToken` for OAuth
  identities and sessions.
- **Flow:** `GET /v1/account/sessions` and `GET /v1/users/{id}/sessions` call
  `render_with_provider_credentials` (`src/account/sessions.rs:182-207`,
  `src/account/user_sessions.rs:185`); `GET /v1/users/identities` and
  `GET /v1/account/identities` decrypt `platform_identities.credentials` and insert all three
  fields (`src/account/identities.rs:186-192`). Session rendering suppresses the tokens only
  when an impersonation header is present; the identity list has no equivalent guard.
- **Impact:** a key with `sessions.read` **or** `users.read` can read the Google/GitHub/etc.
  access and refresh tokens of any user in the project, then act as that user at the provider
  (mail, repositories, cloud). This is a privacy breach and an account-takeover primitive; the
  tokens are exactly the data a user expects to stay inside the provider relationship.
- **Fix:** never return refresh/id tokens; return access tokens only to the owning session and
  only when a dedicated `sessions.credentials.read` scope is present. For admin user-session
  reads, return provider name/uid and `providerAccessTokenExpiry` with empty token fields.
  Encrypt tokens at rest already exists; the gap is the read projection.
- **Status (2026-11-27):** owner decision 3 aligns the read projection with the reference
  instead: a project key (read-only included) receives `providerAccessToken`,
  `providerRefreshToken` and `providerIdToken` on `GET /v1/users/identities` and
  `GET /v1/users/{id}/sessions`, plus the session `secret` digest the `sensitive` rule shows to a
  key (`Model/Session.php:186-193`); impersonation still gets empty fields. Code:
  `src/account/identities.rs` (`list`), `src/account/user_sessions.rs` (`list`). Proof:
  `fixtures/users-admin-proof.mjs` §14. The account-takeover risk above is accepted as
  reference behaviour.

### P-03 — High — Function execution inputs are plaintext R2 objects with cookies and Authorization

- **Data:** HTTP method, path, full body, **all request headers except `x-appwrite-*`**
  (therefore `Cookie`, `Authorization`, `CF-Connecting-IP`, `X-Forwarded-For`, accept-language),
  caller ID and trigger.
- **Flow:** async function execution writes `JobInput` to
  `FUNCTIONS/function-execution-inputs/{project}/{execution}.json` (`src/project/function_executions/jobs.rs:60-62`,
  `:73-82`; header collection at `src/project/function_executions/create.rs:211-217`). Event
  triggers store the event body, which can be a full user profile.
- **Impact:** a plaintext copy of the session cookie and bearer credential sits in R2 for at
  least the execution window, readable by any Cloudflare account role with R2 read. Cleanup is
  best-effort `delete` (`jobs.rs:343-356`); a crash, a project delete or a missing GC row leaves
  the object forever (retention F-12). No encryption envelope, no `Content-Disposition`, no
  bucket-level access log.
- **Fix:** encrypt the input with the same per-file envelope used by `storage/files`, or store
  only a short-lived reference to a sealed D1 row. Strip `Cookie`/`Authorization`/proxy headers
  and forward them separately at run time. Register the key in a cleanup ledger before the put,
  and add an orphan reconciliation by prefix.

### P-04 — High — One event payload feeds every channel, and it contains the full document

- **Data:** full `account_profile` (name, e-mail, phone, prefs, **push targets**), session model
  (client IP, country, provider UID, and for e-mail login the e-mail in `providerUid`), record
  bodies (including field-decrypted attributes), file metadata, message payloads, monitor
  headers/body.
- **Flow:** `platform_outbox.payload` is written by 151 textual producers (for example the
  `platform_user_registered` and `platform_session_started` triggers,
  `migrations/0130_outbox_autoincrement.sql:330-351`; `users` update/delete at
  `src/account/users/update.rs:150-156`, `src/account/lifecycle.rs:68-77`,
  `src/account/users.rs:201-208`). The same string is fanned out to webhooks
  (`migrations/0106_webhooks.sql:73-87`), function event payloads, realtime and the audit
  ledger. Only `users.*`/`teams.*` function payloads get credential-field stripping
  (`src/realtime/delivery.rs:479-500`); IP, e-mail, phone and push targets remain.
- **Impact:** subscribing one webhook or one function to `users.*` exports the entire user
  table over time, with no field selection. Account deletion **adds** a full profile copy to the
  journal and broadcasts it, so erasure becomes a new disclosure. The outbox is capped at
  72 k rows/day, so above that churn the "7-day" copy is unbounded (retention F-01, F-05, F-19).
- **Fix:** define per-event public projections, not whole documents. Exclude `targets`, e-mail,
  phone, IP, prefs, monitor headers/body and any `password*` field from events. For delete
  emit `{"$id": ..., "$deleted": true}`. Let webhook subscriptions choose a field set, and never
  include PII in an event a project has not explicitly opted into.
- **Cross-ref:** retention.md §5.1/§5.3 and F-05/F-19 cover the retention side; this finding
  covers the exposure and minimization side.

### P-05 — High — Push/device tokens are treated as profile fields and copied into events

- **Data:** APNS/FCM/WebPush registration tokens (`identifier`), `providerId`,
  `providerType`, `bundleId`, `environment`, target name.
- **Flow:** targets are stored inside `platform_users.account_profile.$.targets`
  (`src/account/authenticate.rs:630-643`); the target model returns the token verbatim
  (`src/messaging/targets/writes.rs:259-264`). Because the profile is the event payload for
  every `users.update*` (`src/account/users/update.rs:150-156`), each profile change copies all
  push tokens into the outbox, webhooks and functions. `GET /v1/account`, `GET /v1/users` and
  `GET /v1/users/{id}/targets` return them to keys with `users.read`.
- **Impact:** push tokens are device credentials: with the project's provider key they allow
  sending notifications to that device. Replicating them into third-party webhook receivers
  and function payloads is unnecessary for the event's purpose and survives the target's
  revocation until retention deletes the copy. An admin key can enumerate a user's devices.
- **Fix:** move targets to their own table, return them only to the owner or a
  `targets.read` scope, mask `identifier` as `providerType:last4` in admin reads, and exclude
  `targets` from all event projections. Add a trigger/maintenance job that removes expired or
  unregistered tokens.

### P-06 — High — SMTP and LDAP bind passwords are stored in clear

- **Data:** SMTP `password` and LDAP `bindPassword` inside
  `platform_projects.project_metadata` JSON.
- **Flow:** request fields are merged into `metadata["smtp"]`
  (`src/project/smtp.rs:94-99`) and `metadata["ldap"]` (`src/project/ldap.rs:127-129`); the
  project row is updated as plain JSON. The API masks them as `smtpPassword: ""` and
  `ldapBindPassword: ""` (`src/project/model.rs:123`, `:132`), which makes the exposure
  invisible to a casual review. Audit payloads for these routes contain only `{"$id": ...}`, so
  the leak is at rest and to D1 readers, not to events.
- **Impact:** a D1 read (operator, backup, time travel, SQL injection in another module) yields
  the outbound mail password and the directory service account. Those credentials often allow
  sending mail as the organisation or reading the corporate directory, i.e. far more data than
  this project.
- **Fix:** seal both values with `auth_secrets` under a `project-smtp`/`project-ldap` purpose
  and per-record AAD, exactly as webhook secrets and OAuth2 client secrets are sealed
  (`src/project/oauth2/update.rs:390-420` is the model to copy). Return a boolean
  `smtpPasswordSet`/`ldapBindPasswordSet` instead of an empty string, and reject edits that
  would write a clear value.
- **Note:** `docs/retention.md` §5.4 says SMTP passwords are sealed. That sentence is incorrect
  for the current tree; this finding supersedes it.

### P-07 — Medium — Monitor headers/body/URL are plaintext and re-emitted in events

- **Data:** arbitrary HTTP headers (typically `Authorization`, `X-Api-Key`, cookies), request
  body, URL including userinfo/query, DNS/HTTP/TCP probe configuration.
- **Flow:** `MonitorRow` stores `headers`/`body` as strings (`src/alerts.rs:319-322`) and returns
  them in the model (`:355-358`); `monitor_payload_sql` copies them into `monitor.create` and
  `monitor.update` events (`:1872-1892`), which reach webhooks and functions (and realtime when
  an ACL row exists).
- **Impact:** projects use monitors to check authenticated endpoints; the credential then lives
  in D1 in clear and is disclosed to every webhook/function subscribed to monitor events.
  Anyone with `monitors.read`, or a console member in admin mode, can retrieve it.
- **Fix:** seal `headers` and `body` like webhook credentials; return header *names* with
  masked values, and never include either in the event projection. Add a redaction test for
  `Authorization` in monitor payloads.

### P-08 — Medium — Request logs store query strings, IP and user agent

- **Data:** `requestPath` = path + `?` + raw query (OAuth `code`/`state`, magic-url secrets,
  e-mail addresses, search terms), `agent` (UA), `x-appwrite-client-ip`, plus a 14-day retention.
- **Flow:** written for every static-site request (`src/project/site_logs.rs:191-208`) and every
  HTTP function execution (`src/project/function_executions.rs:288-302`); read back through
  `/v1/sites/{id}/logs` and `/v1/functions/{id}/executions`, and copied into the audit payload
  when a log is deleted (`src/project/site_logs.rs:137-150`). Only `logs`/`errors` are masked
  for non-key callers; the path, IP and UA are not.
- **Impact:** a project member with logs read sees every visitor's IP and whatever the client
  put in the query string, including credentials when a site or function proxies an OAuth or
  password-reset callback. The audit copy extends the exposure to event consumers.
- **Fix:** store `path` without the query, or store a query with known secret keys redacted and
  values truncated. Drop the client IP or truncate it (IPv4 /24, IPv6 /48). Mask `requestPath`
  and the IP in the member projection, not only `logs`/`errors`. Keep full detail only behind a
  dedicated `logs.sensitive` scope and a short TTL.

### P-09 — Medium — Webhook failure logs retain the receiver's body and URL query

- **Data:** up to 10 000 characters of the receiver response body, the printable URL (origin +
  path, userinfo stripped but **query kept**), transport error text.
- **Flow:** `failure_log` (`src/webhooks/delivery.rs:139-156`) is stored in
  `platform_webhooks.logs` and mirrored in `platform_webhook_deliveries.error` (`:472-510`);
  `platform_webhooks.logs` is returned by `GET /v1/webhooks` and `GET /v1/webhooks/{id}`
  (`src/webhooks.rs:70-85`) and is overwritten only on the next failure. A receiver that
  echoes the request (debug endpoints, error pages) writes the signed event payload — full
  profile and session IP — into the log.
- **Impact:** a second PII copy, in a table that is not covered by the outbox retention sweep
  and that is readable by any `webhooks.read` caller. The URL query may itself contain a token.
- **Fix:** keep only status + a fixed error category, drop the body entirely (or keep a
  hash/length), and strip the query from the printed URL. Overwrite `logs` on every attempt and
  clear it when the webhook is deleted. `docs/security-review.md` finding #8 covers the secret
  half of this issue; this finding adds the PII copy.
- **Cross-ref:** security-review.md #8.

### P-10 — Medium — VCS job payloads are a permanent store of third-party author data

- **Data:** repository name/URL, branch, commit hash and message, `headCommitAuthorName`,
  **`headCommitAuthorEmail`**, author URL, affected files, pull request number/action.
- **Flow:** every repository webhook inserts the payload into `platform_vcs_jobs.payload`
  (`src/vcs.rs:4941-4963`, `insert_job` at `:5063-5093`; schema
  `migrations/0112_vcs.sql:101-125`). No code reads or deletes these rows.
- **Impact:** commit author names and e-mails of people who never signed up for this product,
  retained indefinitely and replicated per linked resource; also a D1 growth time bomb
  (retention F-02). A data-subject request from a contributor cannot be satisfied because there
  is no index or deletion path.
- **Fix:** delete the job when the build/PR sync completes (the row has `status = 'done'` but no
  writer), keep only the fields the consumer needs (`commitHash`, repository ID, branch), and
  apply a 7-day retention to failed jobs. Do not store author e-mail at all.

### P-11 — Medium — Collection exports decrypt field-level encryption into one file

- **Data:** every selected attribute of every matching record, including attributes marked
  `encrypt`; the exporter explicitly calls `decrypt_record` (`src/migrations/transfer.rs:1363`,
  `:1457`). The file model carries `signature` (MD5 of the plaintext) and the filename.
- **Flow:** the export is written to the project's `default` bucket
  (`src/migrations/transfer.rs:1538-1605`). It is encrypted only if
  `_APP_OPENSSL_KEY_V*` is configured (`:1554-1561`); otherwise the plaintext JSON/CSV is an
  R2 object. `$permissions` is `read:user:{actor}` when the actor is non-empty, otherwise empty
  (`:1573-1577`), and the object inherits the default bucket's policy via the files query.
- **Impact:** field-level encryption protects the row but not the export. A pre-existing default
  bucket with `users`/`any` read grants turns the export into a project-wide download of the
  most sensitive columns. A console session with an empty actor produces a file with no
  per-file grant. The 7-day sweep is rate-capped at 1 200/day.
- **Fix:** always encrypt exports with an ephemeral key (or the master key) regardless of the
  bucket policy; store the object in a dedicated `exports` bucket with no bucket-wide grants;
  require the actor to be non-empty and set a per-file `read:user:{actor}`; add an explicit
  "download export" endpoint that re-checks the actor and logs the access; delete on first
  download or after 24 h.

### P-12 — Medium — Sensitive GETs without `private, no-store`

- **Data:** account profile/prefs (e-mail, phone, name, targets), monitor configuration
  (headers/body), notifications (title/body), usage series (IP/geo dimensions where populated).
- **Flow:** `GET /v1/account`, `GET /v1/account/prefs` and `PATCH /v1/account/prefs` use the
  plain `http::json_response` (`src/account.rs:194`, `:387`); monitors use
  `http::json_response` (`src/alerts.rs:484`, `:494`, `:631`, `:1826`); notifications use it
  too (`src/notifications.rs:203`, `:224`). GraphQL only marks a response private when the
  inner REST response already says `private`/`no-store`
  (`src/graphql.rs:236-245`), so it inherits the gap.
- **Impact:** browsers, corporate proxies and any CDN "cache everything" rule may store a
  response containing profile data, even though the session cookie is HttpOnly. The same
  inconsistency makes a future edge-cache change silently unsafe.
- **Fix:** route every personal-data response through a single helper that always sets
  `Cache-Control: private, no-store` and `Vary: Origin`; add a unit test that iterates the
  account/monitor/notification/usage handlers and asserts the header. Prefer `private_json`
  everywhere and forbid bare `http::json_response` in handlers that return a model.

### P-13 — Medium — Account deletion leaves device metadata and a working device credential

- **Data:** `platform_auth_devices` row: `secret_digest` (valid device credential), `ip`,
  `userAgent`, `countryCode`, `active_user_id` (deleted user ID), `active_session_id`.
- **Flow:** account delete removes `platform_users` (`src/account/lifecycle.rs:68-77`); the
  device row has no FK on `active_user_id` and is only removed by expiry
  (`src/account/devices.rs:404-413`), i.e. up to the session policy maximum of 31 536 000 s
  (one year). No code clears `client_metadata` on user delete.
- **Impact:** the IP/UA of the deleted account remain attributable to the device credential
  (a stable random ID) for up to a year; if the same device later signs into another account,
  the old row still names the deleted user. This is a small but durable record of when/where
  the person used the service.
- **Fix:** on user delete, null `active_user_id`/`active_session_id` and `client_metadata` for
  any device whose active user is the deleted user; alternatively delete the device row when
  its last bound session is gone. Add the same cleanup to the admin user delete.

### P-14 — Medium — A changed e-mail leaves the old address owned forever

- **Data:** old address in `platform_legacy_identity_emails` and in
  `platform_identity_email_owners` (email → user).
- **Flow:** changing the account e-mail updates `platform_users.email` and
  `account_profile.$.email` (`src/account/contact.rs:267-271`) but never updates or deletes the
  legacy/identity rows or the owner mapping. The owner table is populated only from
  `platform_legacy_identity_emails` and `platform_identities.provider_email`
  (`migrations/0104_identity_email_ownership.sql:10-31`), and no trigger watches
  `platform_users.email`. The exposure is therefore concrete for imported users (the legacy
  table) and for accounts that signed in through an OAuth provider; a native password-only
  account has no legacy row, and its old address is limited to the seven-day event copies.
- **Impact:** a correction request ("my old address must go") leaves the imported/provider
  address in D1 indefinitely, and the stale ownership row prevents another user from using it
  (a functional privacy issue for reassigned corporate addresses). The
  `platform_identity_email_conflicts` table additionally has no project FK and survives project
  deletion.
- **Fix:** add a trigger on `platform_users.email` that releases the old owner row when no
  identity/legacy row still claims it; delete `platform_legacy_identity_emails` rows on e-mail
  change after the new address is verified; give `platform_identity_email_conflicts` a project
  FK/sweep. Document whether provider e-mail is retained as identity history and for how long.

### P-15 — Medium — Project-transfer secrets are stored in clear

- **Data:** a 128-bit `secret` that lets the recipient claim a project, plus sender/recipient
  team names and project display name.
- **Flow:** generated at `src/project/directory/transfers.rs:180` and inserted into
  `platform_project_transfers.secret` (`:185-199`); returned to the owner and revealed to the
  recipient with the query secret (`:270`, `:304`, `:472-512`). Unlike every other token, it is
  not hashed or sealed.
- **Impact:** one D1 read yields live project-takeover capabilities. Rows have `expires_at_ms`
  but no sweep, so an old secret can remain claimable if the expiry check is ever bypassed.
- **Fix:** store `secret_digest` (SHA-256) and compare in constant time, as project keys and
  account tokens do; never return the clear secret after creation; add the missing expiry
  sweep.

### P-16 — Medium — Distinct conflict errors enumerate accounts

- **Data:** existence of an e-mail, phone or user ID in a project.
- **Flow:** public registration returns `409 user_already_exists` for a duplicate ID/e-mail/phone
  (`src/account/authenticate.rs:466-472`); magic-url issuance returns
  `409 user_email_already_exists` (`src/account/authenticate/login_tokens.rs:288-294`);
  membership invite (`src/teams/memberships.rs:521-526`), admin create
  (`src/account/users/create.rs:247-251`) and phone change
  (`src/account/contact.rs:328-332`) use similar messages.
- **Impact:** an unauthenticated caller can test whether an address is registered, which is
  personal data in itself and enables credential-stuffing targeting. Rate limits reduce but do
  not remove the oracle.
- **Fix:** return the same generic response and status for "created" and "already exists" on
  public flows (send the same e-mail either way), and reserve distinct errors for authenticated
  admin keys. Log the real reason server-side with a request ID.

### P-17 — Medium (conditional) — Usage dimensions allow IP and precise geolocation

- **Data:** `ip`, `city`, `region`, `postalCode`, `latitude`, `longitude`, `timeZone`,
  `weatherCode`, `isp`, `autonomousSystemNumber`, `connectionType`, `osName`, `clientName`,
  `deviceName`, `queryKeys`, `resourceId`.
- **Flow:** the `/v1/usage/events` and `/v1/usage/gauges` allowlists
  (`src/usage.rs:43-77`) and the D1 schema (`platform_usage_events.dimensions`) accept these
  dimensions; a project key with `usage.read`, or a console member in `mode=admin`, can group
  and filter by them (`src/usage.rs:160-207`). No writer exists in this Worker, so population
  depends on the external stats pipeline; `_APP_USAGE_STATS=enabled` in the shipped `.env`.
- **Impact:** if populated, this is a per-user location and network fingerprint exposed through
  an analytics API, a purpose far beyond "count requests". No k-anonymity/minimum-group
  threshold is applied.
- **Fix:** remove `ip` and precise geo from the allowed dimensions (keep country/continent), or
  truncate/coarsen at write time; enforce a minimum group size; document that usage data is
  pseudonymous but linkable and set a retention that matches the purpose.

### P-18 — Low — Health endpoints aggregate every tenant

- **Data:** total projects, users, records and ready files; D1 footprint computed from
  `platform_users` e-mail/profile/prefs lengths and all record/storage rows.
- **Flow:** `/v1/health/usage` and `/v1/health/stats` run unscoped `SELECT count(*)`/`sum(length(...))`
  over the whole database (`src/health.rs:335-360`, `:385-410`). The key branch of
  `access::require` treats `Scope::HealthRead` as always permitted
  (`src/access.rs:517-521`), so **any valid project API key**, even one without `health.read`,
  reaches these routes.
- **Impact:** a key for one project learns the size and growth of every other tenant — not
  identifiers, but commercially and personally sensitive aggregate data (number of users).
- **Fix:** scope the queries to the caller's project, or restrict these routes to the console
  admin role. Do not compute footprint from user e-mail/profile columns in a tenant-readable
  endpoint. Require an explicit `health.read` grant instead of the unconditional allow.

### P-19 — Low — Whole-document payloads for monitors, memberships and messages

- **Data:** monitor headers/body (P-07), membership `userEmail`/`userName`/`userPhone`
  (`src/teams/memberships.rs:28-48`), message `data` except `image.url`
  (`src/messaging/messages/writes.rs:19`, `:421-428`), alert `acknowledgedByName`
  (`src/alerts.rs:660-680`).
- **Flow:** these are the outbox payloads used by webhooks/functions/realtime; membership PII is
  filtered only for the *other-member* realtime projection, not for the event consumer.
- **Impact:** webhook/function subscribers receive member contact data and message content
  regardless of the project's `membershipsUserEmail`/`membershipsUserPhone` policy, and alert
  acknowledgements disclose staff names to event consumers.
- **Fix:** apply the same policy filter to event projections, not just realtime; emit the
  changed field for updates; omit contact fields from membership events entirely.

### P-20 — Low — The log-redaction helper is not compiled into the Worker

- **Data:** free-text error strings, URLs, e-mail/phone/token-shaped words.
- **Flow:** `src/observability.rs` implements `redact_text`, `redact_url`, `redact_email`,
  `redact_phone` and a structured 5xx line, and its own guide says wiring is not applied
  (`docs/observability-code.md:4`). `src/lib.rs:1-48` has no `mod observability;`; grep finds
  no caller of `redact_text` or `error_log`. All 104 log sites use raw `console_*!`.
- **Impact:** the only redaction in force is Cloudflare's `redact_query_string = true`, which
  covers request URLs, not message text. Most messages are generic and safe today, but
  `health.rs:301` already returns a raw D1 error to the caller, and future code that interpolates
  a value into `console_error!` has no guard. The documented guarantee and the code disagree.
- **Fix:** wire the module (`mod observability;` and the `lib.rs`/`http.rs` hook its guide
  describes) or delete it; replace free-text error logging with the structured event; add a lint
  that forbids `console_*!` with more than a fixed message plus an error category.

### P-21 — Low — Impersonation selectors and fallback cookies travel in headers

- **Data:** target user e-mail/phone/user ID in `X-Appwrite-Impersonate-User-Email`/`-Phone`/`-Id`;
  the current session credential in `X-Fallback-Cookies`.
- **Flow:** the headers are accepted on account/user routes and allowed by CORS
  (`src/cors.rs:9-14`); the session credential is set on every login/refresh and exposed to
  JavaScript through `Access-Control-Expose-Headers` (`src/cors.rs:84`,
  `src/session.rs:195-209`). `X-Fallback-Cookies` is intended for non-browser SDKs.
- **Impact:** the target's e-mail/phone appears in any proxy/access log that records headers
  (the Worker does not log them itself). The fallback header defeats `HttpOnly` for the session
  that just authenticated if a script runs on an allowed origin.
- **Fix:** accept only the user ID selector; use an opaque one-time impersonation grant instead
  of an e-mail/phone. Emit `X-Fallback-Cookies` only when a client explicitly asks for it (SDK
  header) and never on browser-origin responses. Keep the header out of
  `Access-Control-Expose-Headers` by default.
- **Status (2026-11-27):** the browser-origin suppression was reverted by owner decision 6: the
  session and device responses send `X-Fallback-Cookies` exactly when the reference's
  `domainVerification` fails (`app/init/resources/request.php:335-342`, `Account/Base.php:270-272`,
  `Auth/AuthDevice.php:190-210`), so an origin on another registrable domain — or any origin
  against localhost or an IP host — gets the header. Code: `src/session.rs`
  (`fallback_allowed`), `src/account/devices.rs`. Proofs: `fixtures/security-headers-proof.mjs`,
  `worker/proofs/session-security-proof.mjs`.

### P-22 — Low — `platform_list_cache` serves deleted records for up to 24 hours

- **Data:** documents of any list response, including personal fields in user collections.
- **Flow:** `ttl` is capped at 86 400 s (`src/records.rs:320-327`); the cache row is written on
  read (`src/records.rs:509`) and deliberately not invalidated on writes (migration
  `0099_list_cache.sql` header). Reads consult only `expires_at_ms`
  (`src/records/cache.rs:63-96`); the prune deletes expired rows.
- **Impact:** after a record (or a user-owned document) is deleted, a cached list can still
  serve it for the remaining TTL; the copy also lives in D1, outside the record table's
  deletion path. Collections with encrypted attributes are correctly excluded
  (`src/records.rs:392-402`).
- **Fix:** delete cache rows for the collection on create/update/delete (at least on delete),
  or cap `ttl` at 60 s for collections whose schema contains personal attributes. Add a
  `cacheable` policy flag that projects can disable.
- **Update 2026-11-27 (owner decision 7, `docs/product-decisions.md`):** the list cache now
  follows the reference: lists with relationship selects and encrypted attributes are cached
  too, and the cache is purged before and after an update/upsert that sets document
  permissions in a collection with document security (`withPermissionPurge()`), so a revoked
  read is not served from the cache. Record writes otherwise still leave cached pages until
  their TTL, as on the reference. A page holding decrypted or related values is stored sealed
  with the instance key (`src/records/cache.rs` `Context::seal`), so no plaintext of an
  encrypted attribute reaches `platform_list_cache`.

### P-23 — Low — Invitation mail rows keep the recipient address and ciphertext for the membership lifetime

- **Data:** `destination` (invitee e-mail), sealed `content` (invite link with a secret),
  `message_id`.
- **Flow:** written at invite creation (`src/teams/memberships/invitation.rs:99-106`); after a
  successful send the code updates `state`/`message_id` but leaves `destination` and `content`
  (`:244-250`). Only membership deletion cascades the row.
- **Impact:** a confirmed membership keeps the invitee's address forever; the sealed link is
  no longer accepted once the membership is confirmed, but the address and ciphertext remain
  readable to a D1/key reader. Retention F-22 covers the storage angle; this is the PII angle.
- **Fix:** null `content` and clear `destination` (or delete the row) once `state = 'sent'`;
  keep only a hash for idempotency. Expire invite links independently of membership lifetime.

### P-24 — Low — Avatar bytes are orphaned on account, team and project delete

- **Data:** profile photo bytes under `{project}/avatars/users/{userId}/{photoId}` and
  `{project}/avatars/teams/{teamId}/{photoId}`.
- **Flow:** the key embeds the user/team ID (`src/avatars/photo.rs:406-409`); the bucket is
  `AVATARS` or `FILES` (`:539`). Replace deletes the previous object best-effort (`:503-515`),
  and delete replaces the photo with a placeholder (`:225-227`); account/team/project deletion
  cascades only the D1 row, with no GC ledger entry.
- **Impact:** a deleted person's photo remains readable to any R2 reader indefinitely, under a
  key that names their user ID. Retention F-12 covers the orphan mechanics; this is the
  personal-data erasure failure.
- **Fix:** register every avatar put in `platform_storage_gc` (or a dedicated ledger) before the
  put; delete the object in the account/team/project delete path; add a prefix reconciliation
  job for `{project}/avatars/`.

## 5. Data minimization and purpose limitation

| Principle | Status | Evidence | Recommendation |
|---|---|---|---|
| Collect only what the auth flow needs | Partial | `account_profile` stores e-mail in three places (`email`, `$.email`, `$.targets[].identifier`) plus a derived policy block (canonical/free/corporate/disposable flags), `passwordPwned`, `labels`, `prefs` up to 64 KB, and push targets | Keep the canonical contact in one place; compute policy flags at decision time; move push targets out of the profile; document `prefs`/`labels` as user-controlled personal storage |
| Use data only for the purpose it was collected for | Weak | Auth data is reused as analytics dimensions (`ip`, geo, device), as webhook/function event content, and as audit journal content. The `users.update` event reuses the profile for a purpose (integration notification) unrelated to account administration | Define per-channel projections; disable PII in events by default; drop IP/geo from usage; publish a purpose table in the operator docs |
| Keep copies to a minimum | Weak | One profile update writes e-mail/phone/name/push tokens into `platform_outbox`, then copies to every webhook delivery and function payload; `platform_list_cache` holds another copy; exports decrypt another | One event projection, one export policy, no debug copies in scratch tables. Retention F-05/F-19 |
| Limit access to the minimum role | Weak | `users.read` returns hashes and third-party tokens; `sessions.read` returns provider tokens; `health.read` returns global tenant counts; `monitors.read` returns probe credentials | Split credential read into dedicated scopes; make hashes/tokens owner-only; scope health to the project |
| Keep personal data accurate and correctable | Partial | E-mail/phone changes update the profile and target identifier, but leave old identity e-mails and owner rows; audit events keep the old value for 7 days | Release old addresses; make the event history field-delta based |
| Erase on request | Partial | Account delete removes the user row and most cascades, but broadcasts the profile, leaves device metadata, avatars, cache copies, identity conflicts, notifications and backups | See §6 and retention F-19; add an erasure checklist and a deletion receipt |

**Purpose split.** The Worker cannot decide the controller/processor role. A project owner who
configures a webhook URL or a function is sending personal data to a recipient of their choice;
the platform operator is a processor for that transfer. The code neither records the recipient
purpose nor limits which events can be subscribed with PII. Document this in the operator guide
and make PII-bearing events opt-in.

**Out of scope.** Consent records, privacy notices, lawful-basis mapping, DPIA, retention
schedules required by law, and cross-border transfer safeguards are not assessed here.

## 6. Deletion and export paths

### 6.1 What deletes

| Path | Removes | Evidence |
|---|---|---|
| Account delete | `platform_users` row; cascades sessions, identities, memberships, MFA, tokens, passkeys, presences, messaging subscribers/target sessions, MQTT rows, photos, target sequences | `src/account/lifecycle.rs:60-85`; FK graph in migrations |
| Admin user delete | same row/cascades | `src/account/users.rs:201-220` |
| Project delete | every table with a project FK (132 of 146 in retention §6), storage rows cascade and queue R2 deletion, outbox payloads are blanked | `src/project.rs:501`; `src/project/directory/write.rs:225`; `migrations/0130_outbox_autoincrement.sql:371-377` |
| File delete | D1 row; trigger queues `object_key` for `storage::collect_garbage` | `migrations/0013_storage.sql:74-86`; `src/storage/gc.rs:26-56` |
| Sessions | expired rows every 10 min; max-session cleanup on insert; revoked project sessions | `src/events.rs:137-147`; `migrations/0130_outbox_autoincrement.sql:346-360`; `src/workers/deletes.rs:29-41` |
| Devices | expired rows only | `src/account/devices.rs:404-413` |
| Migration export | rows after 7 days (cap 30), object queued by the same delete trigger | `src/workers/deletes.rs:168-195` |
| Outbox/webhook/function payload | 7 days after dispatch; pending webhooks 30 days | `src/workers/maintenance.rs:32-60`; `src/webhooks/delivery.rs:220-254` |
| Site/function logs | 14 days default, capped batch | `src/project/site_logs.rs:245-260`; `src/project/function_executions.rs:315-328` |

### 6.2 What remains

This is the privacy delta against `docs/retention.md` §6 (which already lists the cascade and
R2 gaps); only the PII-relevant additions are repeated here:

| Residue | Why it matters | Fix |
|---|---|---|
| Full profile in `platform_outbox` + webhook/function payloads after delete | erasure *adds* a disclosure (P-04) | tombstone delete event |
| Device `ip`/`userAgent`/credential until expiry (up to 1 year) | durable location/device record (P-13) | clear metadata and retire the device |
| Old e-mail in identity/owner/conflict tables | stale contact data and blocked address (P-14) | release on change |
| Avatar bytes in `AVATARS`/`FILES` | deleted person's photo stays readable (P-24) | GC ledger + delete on user/team/project |
| `platform_team_invite_mail.destination` + sealed link | invitee address survives membership (P-23) | clear on send |
| `platform_list_cache` documents up to 24 h | deleted record still served (P-22) | invalidate on delete |
| `platform_jwt_session_owners`, `platform_identity_email_conflicts`, `platform_notifications` (target project), `platform_monitor_alerts` (acknowledged-by) | pseudonymous or named residue with no user FK | age/sweep them |
| D1 time travel, logical backups, R2 versioning | pre-deletion copies outside the Worker | document the outer bound; age-encrypt backups (`docs/operations.md` §3) |
| Cloudflare Workers Logs/traces | error text and invocation metadata retained by the plan | set the shortest plan retention or disable `persist`; no Logpush |

### 6.3 Export

- There is **no self-service account export** endpoint (`/v1/account` has no `export` route; only
  `GET/PATCH/DELETE` and sub-resources). A data-subject access request must be served by an
  operator with D1 access.
- The only product export is a **collection** export through `/v1/migrations/*` (P-11). It is
  admin-scoped, decrypts field-encrypted attributes, and lands in the default bucket.
- D1 logical backups are the only whole-account export path (`docs/operations.md` §3). They
  contain every tenant and require operator handling; the guide recommends `age` encryption and
  restricted storage.

**Gap:** no subject-access package, no machine-readable "my data" download, no export of
identities/sessions/targets files. If portability is in scope, add a scoped
`POST /v1/account/export` that assembles the profile, identities, sessions (without tokens),
targets (without push identifiers), memberships and owned files into an encrypted, expiring
object, and record the access in an audit event without the payload.

## 7. Operator and processor access to secrets

### 7.1 Secret families

| Secret | At rest | Who can read it | Rotation |
|---|---|---|---|
| `_APP_OPENSSL_KEY_V*` | Worker secret/env | Cloudflare account roles that can read Worker secrets, plus anyone with the committed `.env` | manual; `_CURRENT`/`_OLDEST` support |
| Sealed values (project keys, webhook secret/pass, OAuth2 settings, VCS tokens, messaging credentials, TOTP/recovery, e-mail token links, compute variables) | ciphertext in D1 | anyone with the instance key (previous row) **and** D1 read | re-seal on key rotation is not implemented; old versions remain decryptable |
| SMTP password, LDAP `bindPassword` | **plaintext** in `platform_projects.project_metadata` | any D1 reader | no rotation path beyond overwrite |
| `platform_project_transfers.secret` | **plaintext** | any D1 reader | none (expiry unswept) |
| `platform_vcs_pkce.verifier` | **plaintext** | any D1 reader | single-use, but no expiry sweep |
| Session/API/file tokens | digest/JWT; provider credentials sealed | digest cannot be reversed; sealed values as above | session expiry; key rotation manual |
| Function inputs | **plaintext R2** (P-03) | any R2 reader | deleted after run, best effort |
| Backups | operator-selected | backup reader | operator policy |

### 7.2 Operator implications

- There is **one instance key per deployment, not per tenant**. An operator with the key and D1
  read can decrypt every tenant's provider tokens, webhook secrets, TOTP seeds and project keys.
  This is acceptable for a single-tenant self-hosted deployment and a material risk for a
  multi-tenant hosted one; the doc should state which model is deployed.
- Cloudflare D1 and R2 are encrypted at rest by the provider, but the Worker does not
  field-encrypt PII (names, e-mails, phones, IPs). Any D1 read — including time travel and a
  logical backup — is a full PII read.
- R2 has no bucket-level access logging or per-object ACL in the Worker; the only gate is the
  Worker's own query. An operator can list and read all objects.
- Workers Logs are persisted with `persist = true` (`wrangler.toml`); the account's
  observability role can read them. Retention is Cloudflare's, not the Worker's.
- The repository tracks `.env` (`git ls-files .env`), including
  `_APP_OPENSSL_KEY_V1=your-secret-key`, `_APP_JOBS_SECRET`, `_APP_REVIEWS_SECRET` and
  `_APP_VCS_*_WEBHOOK_SECRET` development values. The file is not in `.gitignore`. An operator
  who edits it for a real deployment can commit production secrets. Untrack it and ship
  `.env.example`.
- `docs/retention.md` §5.4 overstates the sealing coverage; use the table above as the source of
  truth until that sentence is corrected.

### 7.3 Processor hand-offs

| Recipient | Data | Control |
|---|---|---|
| Cloudflare Email Sending (`AUTH_EMAIL`) | recipient address, subject, body, OTP header | binding only; no per-message audit in the Worker |
| SMTP/APNS/FCM/WebPush providers | address/token, message content | project-owned credentials; sealed except SMTP (P-06) |
| Project webhooks | full event payload (P-04) | project-controlled URL; HMAC signature |
| Project functions | event payload or full request (P-03) | project-owned code |
| VCS providers (GitHub/GitLab/Gitea/Bitbucket/Origin/Entire) | repository content, PR/commit data, installation tokens | sealed tokens; outbound requests |
| Review service | reports, source excerpts, PR content, usage | `_APP_REVIEWS_SECRET` shared header |
| Compute executor | function input, environment variables | executor secret; no PII filter in the Worker |

There is no data-processing register, sub-processor list or per-recipient purpose in the
repository. That is an operator/documentation gap, not a code defect.

## 8. Top 15 risks

Ranked by expected privacy harm and fix cost.

1. **Provider OAuth tokens readable by project keys** (P-02) — `users.read`/`sessions.read`
   yields third-party access/refresh tokens for any user. Remove token fields from admin reads.
   *(2026-11-27: kept as reference behaviour by owner decision 3.)*
2. **Password hashes in the admin user model** (P-01) — one key exports every hash and its
   parameters. Gate behind a dedicated credential scope and remove from list responses.
   *(2026-11-27: kept as reference behaviour by owner decision 2.)*
3. **Function inputs in plaintext R2** (P-03) — session cookies and Authorization headers sit
   unencrypted with best-effort cleanup. Encrypt and strip credentials.
4. **Single event payload fanned out to every channel** (P-04) — full profile, IP, phone, push
   tokens and message content reach webhooks/functions; delete broadcasts the profile. Emit
   per-channel projections and tombstone deletes.
5. **SMTP and LDAP passwords in clear** (P-06) — D1/backup readers get mail and directory
   credentials. Seal them like webhook secrets.
6. **Push tokens treated as profile data** (P-05) — device credentials copied into events and
   readable by `users.read`. Move to a dedicated table and exclude from events.
7. **Monitor credentials in clear and in events** (P-07) — `Authorization` headers for probes
   are stored and disclosed. Seal and mask.
8. **Query strings, IPs and UAs in logs** (P-08) — OAuth codes, magic links and addresses are
   readable through the logs API for 14 days. Strip the query and truncate the IP.
9. **VCS job payloads never deleted** (P-10) — contributor names/e-mails retained forever.
   Keep only consumer fields and add retention.
10. **Exports decrypt field encryption** (P-11) — the most sensitive columns land in one
    bucket object, plaintext when no master key. Force encryption and a dedicated bucket.
11. **Erasure leaves device metadata and broadcasts the profile** (P-13 + P-04) — a deletion
    request produces a new disclosure and a year-long device record. Clear devices and
    tombstone the event.
12. **Old e-mail retained after correction** (P-14) — stale contact data and blocked
    re-registration. Release owner/legacy rows on change.
13. **Usage API can slice by IP and precise geo** (P-17) — analytics becomes location
    tracking. Remove or coarsen those dimensions.
14. **Account enumeration through conflict errors** (P-16) — public endpoints confirm whether
    an address exists. Use a uniform response.
15. **Sensitive GETs are cacheable** (P-12) — profile, monitors and notifications lack
    `private, no-store`. Centralize the header.

Below the cut but still worth scheduling: plaintext transfer secret (P-15), fallback-cookie
header (P-21), list-cache staleness (P-22), invite address retention (P-23), avatar orphans
(P-24), health aggregates (P-18), unwired log redaction (P-20), whole-document monitor/membership
events (P-19).

## 9. No issue found

Reviewed and found adequately handled:

- **Project API key secrets:** stored as a 64-hex SHA-256 digest for lookup and sealed with
  per-record AAD for reveal; only a non-JWT key path can reveal, and the model emits an empty
  `secret` otherwise (`src/project/keys.rs:124-125`, `:184-186`, `:290-296`).
- **Webhook signing secret and basic-auth password:** sealed, never returned after create/rotate,
  `authPassword` always empty (`src/webhooks.rs:70-85`; `src/webhooks/delivery.rs:88-93`).
- **OAuth2 client secrets:** sealed with project/sequence AAD; the view returns an empty
  secret; endpoint URLs with userinfo/password are rejected
  (`src/project/oauth2/update.rs:275-350`, `:396-420`; `src/project/oauth2.rs:189-214`).
- **VCS installation access/refresh tokens:** sealed with project/installation AAD and never
  serialized in the installation model (`src/vcs.rs:1900-1907`).
- **TOTP seeds, recovery codes and MFA challenge codes:** sealed per user/record; the API
  returns only counts (`src/account/mfa/factors.rs:169`, `:284`;
  `src/account/mfa/challenges.rs:77`).
- **E-mail token links and OTPs:** sealed with a context binding, cleared after delivery or
  expiry, and the audit payload is written before the clear secret is attached
  (`src/account/email_tokens.rs:227-266`, `:300`; `src/account/email_tokens/delivery.rs:36-48`).
- **Session secrets:** stored as SHA-256 digests; the session model always blanks `secret`, and
  provider credentials are suppressed when impersonating (`src/session.rs:184-186`;
  `src/account/sessions.rs:193-199`).
- **Realtime credential stripping:** `password`, `hash`, provider tokens, recovery codes, TOTP
  seeds, authenticators, sessions and targets are removed from `users.*`/`teams.*` function
  payloads; membership PII is policy-filtered for other members
  (`src/realtime/delivery.rs:100-125`, `:479-500`).
- **Abuse counters:** e-mail/phone/IP subjects are SHA-256 hashed, project-scoped and pruned
  hourly; no clear identifier is stored (`src/account/abuse.rs:79-83`, `:194-201`).
- **Passkeys:** only public-key documents, random handles and proof digests are stored; no
  biometric data (`migrations/0031_project_settings.sql`, `0032_passkey_ceremonies.sql`).
- **File bytes and keys:** random per-file 32-byte keys, AES-256-GCM segmented with AAD, keys
  wrapped by the instance key and stored beside the object (single upload) or in an in-progress
  multipart row (wrapped); filenames are not in the object key or R2 metadata
  (`src/storage/files/encryption.rs:16-64`, `src/storage/files/upload.rs:228-239`, `:254`,
  `src/storage/files/multipart.rs:160-172`).
- **Encryption key placeholder rejection:** both `auth_secrets` and the file cipher reject the
  shipped `your-secret-key` and fail closed (`src/auth_secrets.rs:31-45`;
  `src/storage/files/encryption.rs:95-105`).
- **Uploaded file delivery:** `Content-Disposition` strips controls/quotes, the MIME is
  re-encoded, `Cache-Control: private, no-store`, `nosniff` and a sandbox CSP are set
  (`src/storage/files/delivery.rs:180-205`).
- **File tokens:** signed JWTs, verified against the live file row by object key, so a token
  cannot serve bytes after the file row is deleted (`src/storage/tokens.rs:248-320`).
- **List cache and encrypted fields:** collections with an encrypted attribute are never cached
  (`src/records.rs:392-402`); the cache key covers project, roles, privilege, query, schema
  revision and permissions (`src/records/cache.rs:52-96`).
  *Superseded 2026-11-27 (decision 7):* encrypted lists are cached like the reference, but the
  cached page is sealed with the instance key; the row holds an envelope, never plaintext
  (`database-reference-alignment-proof.mjs`).
- **CORS:** allowed origins are reflected only after an allowlist check; no wildcard with
  credentials (`src/cors.rs:24-67`).
- **Error bodies:** structured JSON/XML with fixed messages and no stack traces; the exceptions
  are the raw health storage error (`src/health.rs:301`), the screenshot/provider detail noted
  in `docs/security-review.md` #19, and the enumeration messages in P-16.
- **Usage gauges:** the local writer stores `{}` dimensions and aggregate counts only
  (`src/workers/stats.rs:98-103`); the event side is P-17.
- **Export encryption flag:** the export file now reports `encryption: envelope.is_some()`
  instead of claiming encryption while writing plaintext
  (`src/migrations/transfer.rs:1594`), correcting `docs/security-review.md` #6 at the model
  level; the plaintext-when-no-key case remains P-11.
- **No third-party analytics SDK:** no tracking pixel, analytics client or external log sink in
  the Worker; the only outbound paths are the processor hand-offs in §7.3.

## Appendix A — The 52 personal-data tables

The family overview in §2.2 is representative; this list is the exact count. A table is included
when it holds an identifier, contact value, device/network value, or a copy of one. Credential
tables that also name a user or team are included here as well as in Appendix B.

- **Identity and contact (8):** `platform_users`, `platform_legacy_identity_emails`,
  `platform_identities`, `platform_identity_email_owners`,
  `platform_identity_email_conflicts`, `platform_memberships`, `platform_user_photos`,
  `platform_team_photos`.
- **Authentication and recovery (12):** `platform_sessions`, `platform_auth_devices`,
  `platform_auth_attempts`, `platform_account_tokens`, `platform_mfa`,
  `platform_mfa_challenges`, `platform_passkeys`, `platform_passkey_challenges`,
  `platform_passkey_handles`, `platform_passkey_tokens`, `platform_session_refresh`,
  `platform_jwt_session_owners`.
- **OAuth and provider access (4):** `platform_oauth2_flows`, `platform_oauth2_login_proofs`,
  `platform_project_oauth2`, `platform_vcs_pkce`.
- **Event and log copies (9):** `platform_outbox`, `platform_webhook_deliveries`,
  `platform_function_event_payloads`, `platform_site_logs`, `platform_function_executions`,
  `platform_list_cache`, `platform_presences`, `platform_notifications`,
  `platform_schedules`.
- **Messaging and MQTT (8):** `platform_messaging_messages`,
  `platform_messaging_message_search`, `platform_messaging_subscribers`,
  `platform_messaging_delivery_recipients`, `platform_messaging_target_sessions`,
  `platform_mqtt_connections`, `platform_mqtt_rates`, `platform_mqtt_cursors`.
- **Files and media (4):** `platform_storage_files`, `platform_file_tokens`,
  `platform_videos`, `platform_video_captions`.
- **VCS, reviews and monitors (4):** `platform_vcs_jobs`, `platform_review_reviews`,
  `platform_review_learnings`, `platform_monitor_alerts`.
- **Tenant configuration and usage (3):** `platform_projects`, `platform_project_transfers`,
  `platform_usage_events`.

**52 total.** The count excludes the generic record store (`platform_data_records`,
transactions, import scratch), which can contain any personal data a project chooses to store,
and the pure metadata tables (counters, sequences, digests without an identifier).

## Appendix B — The 25 credential/access tables

`platform_users` (password hash), `platform_sessions` (digest, sealed provider credentials),
`platform_auth_devices` (digest, metadata), `platform_account_tokens` (proof digest, sealed
link), `platform_mfa` (sealed TOTP/recovery), `platform_mfa_challenges` (sealed code),
`platform_passkeys` (public key), `platform_passkey_challenges`, `platform_passkey_tokens`,
`platform_passkey_handles`, `platform_identities` (sealed provider credentials),
`platform_project_keys` (digest + sealed secret), `platform_session_refresh` (nonce),
`platform_oauth2_flows` (state digest), `platform_oauth2_login_proofs` (proof digest),
`platform_project_oauth2` (sealed settings), `platform_vcs_installations` (sealed tokens),
`platform_vcs_pkce` (plaintext verifier), `platform_compute_variables` (sealed value),
`platform_messaging_provider_catalog` (sealed credentials), `platform_webhooks` (sealed
secret/password), `platform_project_transfers` (plaintext secret), `platform_file_tokens`
(access grant), `platform_jwt_session_owners` (session ownership), `platform_projects`
(plaintext SMTP/LDAP credentials).

## Appendix C — Method, limits and reproducibility

- **Schema:** all `CREATE TABLE`, `ALTER TABLE ... ADD COLUMN`, `CREATE VIEW`, `CREATE VIRTUAL
  TABLE` and trigger definitions were parsed from `crates/fullboard/worker/migrations/*.sql`
  (123 files at inspection, 161 create-table statements in the original set plus later ones,
  ≈148 live ordinary tables). Table counts cross-check with `docs/retention.md` §1.
- **Handlers:** every `src/**/*.rs` file was searched for `email|phone|password|token|secret|ip|
  user.?agent|identity|credential|destination`. Flows were traced from handler to SQL to the
  outbox/response/log/R2 write and back through the read path.
- **Counts:** `INSERT INTO platform_outbox` occurrences in Rust (111) plus migration triggers
  (40); `console_log!`/`console_warn!`/`console_error!` (104); `private_json(` (135);
  `http::json_response(` (108); `no-store` (32). Counts are textual snapshots taken while other
  documents in the tree were being edited; they are reproducible with the greps above but may
  drift by a few sites.
- **Not verified at runtime:** no D1 query, R2 listing, HTTP request, provider call or Cron
  execution was performed. The conditionality markers (P-17, P-18, P-11) state what would need
  to be true in deployment.
- **Not in scope:** the PHP/self-hosted stack, `apps/console`, the review service, the compute
  executor, the browser/screenshot service, provider SDK internals, and legal-basis/consent
  analysis.