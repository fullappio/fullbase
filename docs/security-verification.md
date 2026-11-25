# Security Verification — Worker Modules Security Review

- **Date:** 2026-11-24
- **Review under verification:** [`docs/security-review.md`](security-review.md)
- **Snapshot:** working tree at `fd8095617e` (2026-11-24T23:08Z), 170 dirty entries observed. The branch was still moving while this document was written; line numbers are from that snapshot.
- **Scope:** `crates/fullboard/worker/src/{vcs.rs,vcs/**,access.rs,project.rs,s3/**,s3.rs,storage/files/encryption.rs,storage/files/{upload,delivery,multipart}.rs,avatars/generated.rs,webhooks.rs,webhooks/**,migrations.rs,migrations/**}` plus the proof fixtures under `crates/fullboard/migration/fixtures/`.
- **Method:** read-only static review of the current tree, plus inspection of the proof fixtures and the release notes. No Worker was built or started, no `cargo test` or proof script was run, and no HTTP/S3/OAuth/provider request was made. No code, configuration, migration, RFC or existing document was changed; this file is the only artifact.
- **Second pass (2026-11-24T23:5xZ):** findings 10 and 18 were re-implemented and re-reviewed; findings 4 and 17 were re-read but their file (`avatars/generated.rs`) is being edited by a concurrent change and was not touched. This pass ran `cargo +1.99.1 check -p fullboard-worker --offline` and `rustfmt +1.99.1 --check` on the changed files. The crate does not currently compile because of unrelated in-flight edits in `alerts/evaluate.rs`, `database_queries.rs`, `messaging/dispatch/`, `mqtt`, `oidc_mock` and `vcs/jobs.rs`; none of the files changed here produces a diagnostic. No proof script was executed, so the runtime status stays **not re-verified**.
- **Runtime status:** **not re-verified in this pass.** The proof fixtures listed below assert the fixed behaviour, but no run log for the new scenarios is committed. `docs/release-notes.md:48` still says the S3 SigV4 fix needs runtime re-verification, and `docs/release-notes.md:195` and `:203` say the VCS/S3/storage fixes need a disposable runtime test. The only recorded pass that covers a reviewed fix is the storage-encryption proof (`docs/release-notes.md:46`: 12 scenarios, including rejection of the placeholder key).

Status legend:

- **Fixed** — the reviewed defect is absent in the current source and no bypass was found in the changed path. Runtime evidence is called out separately.
- **Partially fixed** — the main path is closed but a residual bypass, trust boundary or coverage gap remains.
- **Open** — the reviewed defect is still present, or no fix exists in the tree.
- **Not reproducible** — the reported defect could not be reproduced from the source.

## Summary

| # | Severity | Area | Status | Key evidence |
|---|----------|------|--------|--------------|
| 1 | Critical | VCS `mode=admin` cross-tenant | **Fixed** | `vcs.rs:435-459`, `project.rs:75-108`; `vcs-proof.mjs` foreign-console scenario |
| 2 | High | Storage encryption placeholder key | **Fixed** | `storage/files/encryption.rs:95-105`; `storage-encryption-proof.mjs` placeholder scenario |
| 3 | High | S3 SigV4 hex/raw comparison | **Fixed** (runtime pending) | `s3/auth.rs:187-190`, `133-145`, AWS vectors at `:526-577`; `s3-gateway-proof.mjs` |
| 4 | High (conditional) | Avatar screenshot SSRF/redirect/rate limit | **Partially fixed** | `avatars/generated.rs:713-722`, `867-917`, `786`, `178-223` |
| 5 | Medium | Webhook synchronous drain | **Fixed** | `webhooks/delivery.rs:192-219`, `events.rs:54-56`, `webhooks.rs:220` |
| 6 | Medium | Migration export encryption | **Fixed** | `migrations/transfer.rs:1538-1616`; `migrations-api-proof.mjs` encrypted round trip |
| 7 | Medium | VCS session `$permissions` | **Fixed** | `vcs.rs:481-510`; `vcs-proof.mjs` limited-developer scenario |
| 8 | Medium | Webhook log redaction | **Fixed** | `webhooks/delivery.rs:99-110`, `139-157`, `408-412` |
| 9 | Medium | VCS provider redirects / receipt `exp` | **Fixed** (receipt untested) | `vcs.rs:1013-1016`, `2476-2481`; `vcs-proof.mjs` provider-redirect scenario |
| 10 | Medium (conditional) | Outbound destination DNS pinning | **Partially fixed** | `outbound.rs:76-242`; `migrations/providers.rs:259-301`; webhooks/avatars call sites not wired |
| 11 | Low | S3 signed-header rules | **Fixed** | `s3/auth.rs:133-145`, `287-302`; `s3-gateway-proof.mjs:558-605` |
| 12 | Low | Migration IPv4-mapped IPv6 | **Fixed** | `outbound.rs:145-170`; `migrations-api-proof.mjs:907-944` |
| 13 | Low | VCS OAuth state/redirect/PKCE | **Fixed** (Bitbucket note) | `vcs.rs:1401-1410`, `1175/1203/1533-1539`, `1342-1382`; `vcs-proof.mjs:794-832` |
| 14 | Low | VCS webhook body buffering | **Fixed** | `vcs.rs:4374-4395`, call at `:4336`; `vcs-proof.mjs:874-879` |
| 15 | Low | Webhook 3xx marked delivered | **Fixed** | `webhooks/delivery.rs:384-403`; `webhooks-proof.mjs:518-531` |
| 16 | Low | Avatar SVG CSP | **Fixed** | `avatars/generated.rs:485-493`; `avatars-proof.mjs:450-459` |
| 17 | Low | Avatar rate limit / decode budget | **Partially fixed** | `avatars/generated.rs:38-43`, `117-121`, `178-223`; `avatars-proof.mjs:770-811` |
| 18 | Low | Migration provider credentials in GET | **Fixed** | `migrations/providers.rs:63-88`, `:305-340`; `migrations-api-proof.mjs:1176-1241` |
| 19 | Low | Screenshot error detail | **Fixed** | `avatars/generated.rs:821-840`, `921-923` |
| 20 | Low | Migration import read limit | **Fixed** | `migrations/transfer.rs:893-921`; `migrations-api-proof.mjs:843-880` |

**Counts:** 17 Fixed, 3 Partially fixed, 0 Open, 0 Not reproducible.

---

## 1. Critical — VCS `mode=admin` bypasses project membership

**Status: Fixed.**

**Code path.** `vcs.rs:386-516` is the single authorization gate for every project-scoped VCS route; the public `authorize`/`callback`/`events` routes are dispatched before it (`vcs.rs:320-343`). The admin branch no longer trusts `console_proof` alone:

- `vcs.rs:435` tests `access::admin_mode`.
- `vcs.rs:440-443` proves the console session with `project::console_proof`.
- `vcs.rs:444-450` selects the target row with `project::GRANTED`, binding `project`, the proof JSON and the VCS scope list (`vcs.rs:389`, `:518-520`).
- `vcs.rs:451-455` answers `project_not_found` for a foreign console account, without confirming that the target exists.
- `vcs.rs:456-459` applies `rest_enabled` / VCS service enablement, then returns `Caller { project, actor }`.

`project::GRANTED` (`project.rs:75-108`) is the same predicate used by migrations (`migrations.rs:149-163`) and reviews (`reviews.rs:258-272`). Its session branch (`project.rs:78-104`) requires:

- `s.project_id='console'` and `target.id<>'console'`;
- a `platform_memberships` row for the console user and the project's `teamId`, with `confirmed=1`;
- `owner`/`admin`/`developer` (or project-prefixed) roles;
- the target project's `$permissions` read grant for that team/role when `$permissions` is present;
- the `teamInternalId` guard;
- session/user validity (`enabled`, `password_reset_required`, factors, invalidation stamp);
- the project is not in `status=deleting` (`project.rs:105-107`).

The admin branch therefore cannot read another tenant's installations: every later query still uses `caller.project`, e.g. `installation_row` (`vcs.rs:573-579`), `installation_for_project` (`vcs.rs:582-589`), `get_installation` (`vcs.rs:617`), `delete_installation` (`vcs.rs:625`), and `authorize_redirect` (`vcs.rs:1384`).

**Proof.** `crates/fullboard/migration/fixtures/vcs-proof.mjs:405-466` seeds a console account (`console-foreign`) that is only a member of project B's console team, then calls twelve project-A VCS routes with `mode=admin` and asserts 401/404 plus absence of the protected fields. It also asserts the foreign `DELETE` changed nothing and that project B still works for its owner. Scenario: `vcs_project_membership_and_permissions_required`. This is a proof fixture; no run output is committed.

**Residual / new issue.** No cross-tenant bypass found. The branch reuses the same `GRANTED` predicate as the reference; the scope list is only consulted in the key branch of `GRANTED`, which matches `migrations::Grant::authenticate` (console sessions are not scope-limited).

---

## 2. High — storage encryption accepts the shipped placeholder key

**Status: Fixed.**

**Code path.** `storage/files/encryption.rs:95-105` now filters both the empty value and the shipped placeholder:

```rust
.filter(|value| !value.is_empty() && value != "your-secret-key")?;
```

`master_key` (`:89-93`) returns `None` for that case. The upload path fails closed with `encryption_key_missing` before writing anything (`storage/files/upload.rs:208-209`); the multipart finalize path does the same (`storage/files/multipart.rs:428-429`). `Envelope::open` (`encryption.rs:142-146`) also uses `master_key_for`, so an object marked with an envelope cannot be decrypted with the placeholder either.

**Proof.** `crates/fullboard/migration/fixtures/storage-encryption-proof.mjs:581-593` restarts Miniflare on the same D1/R2 state with `_APP_OPENSSL_KEY_V1=your-secret-key`, creates a bucket that requests encryption, uploads a file, and asserts a `500 general_server_error` with `Encryption key is not configured… _APP_OPENSSL_KEY_V1` and no D1 row. Scenario: `placeholder_key_rejected`. The scenario table and expected output are in `storage-encryption-proof.md:52-57` and `:132`. `docs/release-notes.md:46` records the encryption proof as 12 scenarios verified, including the placeholder case.

**Residual / new issue.** This is intentionally fail-closed for existing data too: an object already encrypted with the placeholder becomes unreadable after the fix (500 on delivery). That is a data-availability consequence for a deployment that shipped the placeholder, not a bypass. The requested Rust unit test for `master_key` is not present; the Miniflare proof is the only executable check.

---

## 3. High — S3 SigV4 verification rejected every valid signature

**Status: Fixed** at code level. Runtime re-verification is still pending.

**Code path.** `s3/auth.rs:187-190` now hex-encodes the computed HMAC before the constant-time comparison:

```rust
let expected = hex_encode(&hmac_sha256(signing_key.as_slice(), string_to_sign.as_bytes()));
if !constant_time_eq(expected.as_bytes(), signature.as_bytes()) { continue; }
```

`signature` is required to be 64 lowercase hex characters (`s3/auth.rs:133-145`, `is_sha256_hex` at `:498-500`), and `hex_encode`/`constant_time_eq` are at `:475-496`. This matches the 64-character hex sent in `Authorization: … Signature=…` and `X-Amz-Signature=…`.

**Signed-header rules.** `s3/auth.rs:138-139` now requires `host` in `SignedHeaders` for both forms and `x-amz-content-sha256` for header-signed requests. `verify_signed_amz_headers` (`:270-284`) requires every other `x-amz-*` header to be signed. `verify_payload` (`:287-302`) rejects every value that is not the sha256 hex of the body, including `UNSIGNED-PAYLOAD` and every `STREAMING-*` form.

**Proof.** Unit tests exercise the AWS S3 “GET Object” header-signed vector and the presigned-URL vector, plus a comparison test that rejects raw-vs-hex and uppercase (`s3/auth.rs:526-577`). `crates/fullboard/migration/fixtures/s3-gateway-proof.mjs` drives real header-signed and presigned operations: valid presigned GET at `:490-496`, invalid signature at `:540-547`, unsigned `x-amz-*` header at `:549-556`, and `signed_header_rules` at `:558-605` (unsigned payload rejected, missing `host` rejected, missing `x-amz-content-sha256` rejected).

**Runtime caveat.** `docs/release-notes.md:48` explicitly says: “The S3 SigV4 finding still needs runtime re-verification although the working tree now compares a hex-encoded HMAC.” Do not treat the proof fixture as a recorded pass.

---

## 4. High (conditional) — screenshot endpoint can be used as an internal-network SSRF pivot

**Status: Partially fixed.** Re-read in the second pass; `avatars/generated.rs` is being edited by a concurrent change (mtime 2026-11-24T23:59Z, line numbers below shifted from the first pass) and was deliberately not modified by this review. The new `outbound` helper (Finding 10) is available for the remaining wiring.

**What changed.**

- `avatars/generated.rs:713-722` validates the caller URL with `public_url` and then resolves the **entire top-level redirect chain in the worker** before contacting the browser service.
- `screenshot_destination` (`:867-917`) uses `RequestRedirect::Manual`, re-runs `public_url` on every hop, caps the chain at `MAX_REDIRECTS`, and returns fixed `avatar_remote_url_failed` messages for non-public hops and too many redirects.
- The browser request is built with the final URL and `allowRedirects: false` (`:786`), so a compliant browser service does not follow a second redirect chain.
- The worker→browser call itself now uses `RequestRedirect::Error` and requires a 2xx response (`:818-834`); a redirect from the browser service is refused instead of followed.
- The route is rate-limited: `throttle` (`:178-223`) is applied to `image`, `favicon` and `screenshot` (`:117-121`), 60 requests per 60 s per project + caller address.

**Proof.** `crates/fullboard/migration/fixtures/avatars-proof.mjs` blocks `10.0.0.5`, `169.254.169.254`, `127.0.0.1` and `localhost` in its outbound stub (`:125-134`). It asserts private destinations for all three routes (`:474-494`), that the browser receives `allowRedirects:false` and the validated final URL (`:496-545`), that a browser-service redirect is refused (`:548-571`), and that the 61st screenshot request returns 429 after rotating `X-Forwarded-For` (`:770-811`).

**Residual bypass (flagged).**

- The worker only controls the top-level document navigation. The browser service still fetches **subresources** (iframes, images, scripts, CSS, fetch/XHR) from its own network position. The code comment before `screenshot_destination` explicitly says the deployment must enforce the same private-address block on the browser service's own egress and subresource requests, and that this process cannot inspect them. The repository does not contain that browser-side policy.
- DNS rebinding is still possible: the worker resolves the hostname for its pre-flight GET, and the browser resolves it again when rendering. A hostname that answers public for the worker and private for the browser is not detected. `outbound::pin` closes this for the worker's own fetches (`avatars/generated.rs` `fetch` currently around `:1089-1118`), not for the browser.
- `allowRedirects` is a request field with no in-repo browser contract. If the deployed browser service ignores it, top-level page navigation can redirect; the worker only refuses a redirect returned directly to its own POST.

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:765-834` plus the browser-service deployment (`_APP_BROWSER_HOST`).

---

## 5. Medium — webhook delivery ran synchronously inside API requests

**Status: Fixed.**

**Code path.** The request handler `webhooks.rs:220-255` no longer calls `drain`; the only call site is the Cron Trigger handler:

- `events.rs:54-56`: `crate::webhooks::drain(&env, None)` after the other scheduled maintenance.
- `webhooks/delivery.rs:192-219`: `drain` claims at most `BATCH = 5` (`:34`), stops when `BUDGET_MS = 20_000` (`:35`) has elapsed, and processes each delivery sequentially with a 15 s `AbortSignal` (`:30`, `:380`).
- `delivery.rs:222-255`: `prune` still removes delivered/failed/skipped rows after 7 days, and now removes `pending`/`sending` rows after 30 days (`PENDING_RETENTION_MS`, `:37`), logging the expired count.
- The deployment has a per-minute Cron Trigger (`crates/fullboard/worker/wrangler.toml:64`).

**Proof.** `crates/fullboard/migration/fixtures/webhooks-proof.mjs:141-154` invokes `worker.scheduled` for every settle, and `:344-346` asserts a `GET /v1/webhooks` does not produce an outbound request. The delivery still succeeds through the scheduler (`signed_delivery_from_outbox`). This is a proof fixture; no run output is committed.

**Residual / new issue.** Delivery now depends on the Cron Trigger; a deployment without the scheduled handler would queue forever. The budget is checked before claiming the next row (`delivery.rs:200-203`), so a pass can overshoot 20 s by one 15 s delivery (up to ~75 s). That is a scheduler latency issue, not an API-request block.

---

## 6. Medium — migration exports claimed encryption but were stored as plaintext

**Status: Fixed.**

**Code path.** `migrations/transfer.rs:1538-1616` now prepares the export through the storage envelope:

- `ensure_default_bucket` (`:1618-1648`) creates the default bucket with `encryption` reflecting whether an instance key is available, using `ON CONFLICT DO NOTHING`.
- `create_export_file` creates a per-file `Envelope` when `encryption::master_key(env)` is present (`:1556-1561`), encrypts the CSV/JSON bytes (`:1558-1561`), writes the object with `open-ssl-*` custom metadata (`:1563-1568`), records `sizeActual` as the stored (encrypted) length and `encryption: envelope.is_some()` (`:1588-1593`).
- `read_object` (`:893-921`) opens the envelope from R2 custom metadata and decrypts before parsing, so an encrypted upload created by the normal storage path can now be imported. It also checks `head.size()` against `stored_limit()` **before** `bucket.get`, then checks the streamed length and the plaintext length.

**Proof.** `crates/fullboard/migration/fixtures/migrations-api-proof.mjs:750-805` uploads an encrypted JSON file, asserts the R2 custom metadata contains `open-ssl-cipher`/`open-ssl-key`, asserts the stored bytes do not contain the plaintext marker, downloads and imports it. `:807-840` exports the collection, asserts `encryption:true`, `sizeActual > sizeOriginal`, the same custom metadata, non-plaintext bytes, a successful download, and a re-import of the encrypted export. Scenarios: `encrypted_import` and `encrypted_export_round_trip`.

**Residual / new issue (flagged).** The export chooses encryption from the presence of the master key, not from the default bucket's `encryption` policy. If the bucket was created earlier with `encryption=true` and the key is later removed, `create_export_file` writes plaintext (with `encryption:false` in the file model) while the bucket model still says `encryption=true`. Normal storage uploads fail closed in that state (`upload.rs:208-209`); exports do not. The file model is truthful, but the bucket policy is not applied. This is an edge-case policy gap, not the original “both claim encrypted” defect.

---

## 7. Medium — VCS session authorization skipped project `$permissions`

**Status: Fixed** in behaviour. The implementation is an inline equivalent of `GRANTED`, not a literal reuse.

**Code path.** `vcs.rs:473-510` replaces the old role-only check with a single `SessionGrant` query over `platform_projects p`:

- `EXISTS` over `platform_memberships m` for `m.project_id = p.id`, `m.user_id = ?2`, `m.confirmed = 1`;
- allowed roles `owner`, `admin`, `developer` and the project-prefixed forms (`:487-489`);
- if `project_metadata.$permissions` is absent, only `owner`/`developer` (and project-prefixed owner/developer) (`:491-493`);
- if present, an exact `read("team:<m.team_id>/<role>")` grant must exist (`:494-498`);
- `grant.granted == 0` returns `general_unauthorized_scope` (`:508-510`).

The session itself was already resolved and checked by `session::resolve` (`vcs.rs:461-472`), which covers expiry, invalidation, user enabled, password-reset and factors (`session.rs:69-113`).

**Proof.** `vcs-proof.mjs:462-466` seeds `limited-a` as a confirmed `developer` in project A whose `$permissions` grants only `read("team:team-a/owner")`, then asserts `GET /vcs/installations` with that project session returns `401 general_unauthorized_scope` and no `installations`. The owner session still lists four installations. Scenario: `vcs_project_membership_and_permissions_required` (same block as Finding 1).

**Residual / new issue (flagged).** The inline SQL differs from `project::GRANTED` in two ways: it does not require `m.team_id` to equal the project's `project_metadata.teamId`, and it omits the `teamInternalId` / `team.source_sequence` guard (`project.rs:84-94`). It only grants when an explicit `$permissions` entry names that same team, so this is not a cross-tenant path, but it is a consistency gap with the shared predicate. The review recommended reusing `project::GRANTED`; that was not done literally.

---

## 8. Medium — webhook logs retained URL query values and raw fetch errors

**Status: Fixed.**

**Code path.** `webhooks/delivery.rs:99-110` `printable_url` now clears userinfo, **query** and fragment, leaving only origin/path. `failure_log` (`:139-157`) writes a fixed `URL:`, `Method:`, optional `Status code:`/body, or `Client Error: {error}`. Transport failures are replaced with the fixed `Transport error` category in the `unwrap_or_else` at `:408-412`; every other `Outcome::Failed` constructed in `step` uses a fixed message (`:295-299`, `:313-317`, `:328-332`, `:346-350`), and the 3xx/4xx path deliberately uses `error: String::new()` (`:390-403`). The log is stored through `failure` at `:486-503`.

**Proof.** `webhooks-proof.mjs:427-449` configures a failing webhook with `?token=log-secret`, then asserts the stored log contains the path but neither the signing key nor `log-secret`. `:534-547` asserts a transport error is logged as `Client Error: Transport error` and contains neither `transport-secret-token` nor the raw `internal detail` text. Scenario `transport_error_redacted`; the query-redaction assertion is inside `retry_failure_accounting_and_pause`.

**Residual / new issue.** If a stored URL cannot be parsed by `Url::parse`, `printable_url` returns the raw string (`:107`), including any query. Webhook creation validates the URL, so this requires legacy/corrupt data. The receiver's response body is still logged (capped at 10,000 chars); that is intentional reference behaviour, not the reviewed defect.

---

## 9. Medium — VCS provider requests followed redirects with bearer tokens

**Status: Fixed.** Receipt expiry is fixed in code but has no proof scenario.

**Code path.**

- `vcs.rs:1002-1031` `send` builds every provider request with `RequestRedirect::Error` (`:1016`), so a provider redirect fails the request instead of forwarding `Authorization: Bearer …` or the OAuth token-exchange body (which contains the client secret).
- `verify_receipt` (`vcs.rs:2434-2500`) now requires `exp` and `iat` (`:2476-2481`), rejects `exp <= iat`, caps `exp-iat` at 3600 s, allows 300 s clock skew, and checks `nbf`; the Entire branch additionally checks `aud` and `installation_id` (`:2485-2498`).
- The receipt lock now uses `receipt-<sha256(full receipt)>` (`:1903-1908`), inserted into the project-scoped `platform_vcs_state_locks` table in the same batch as the state claim (`:1912-1929`). It is not explicitly provider-bound, but the receipt signature is provider-specific (Origin JWKS vs Entire JWKS), so a receipt cannot cross providers.

**Proof.** `vcs-proof.mjs:865-872` turns on a provider redirect to `https://evil.example/token` for the GitHub App token endpoint and asserts the VCS call returns `400 general_provider_failure` and `evilRedirectHits === 0`. Scenario: `provider_redirects_do_not_forward_tokens`. `:834-863` tests Entire event tokens with missing `exp`, missing `iat`, and an over-long lifetime; all return 401. There is **no** proof scenario for Origin/Entire **installation receipts** or for token-exchange redirects specifically.

---

## 10. Medium / conditional — outbound destination checks are not DNS-pinned

**Status: Partially fixed.** The provider destinations are resolved and pinned; the webhook and avatar call sites are not wired yet.

**What changed.** A new `crates/fullboard/worker/src/outbound.rs` holds the destination policy, ported from the reference `Utopia\Client\Destinations\PublicInternet` and `Appwrite\Network\Validator\PublicHostname`:

- `public_url` (`:76-87`) accepts an absolute `http(s)` URL with no userinfo and a public host.
- `public_host` (`:89-114`) refuses `localhost`, `.localhost`, `.local`, `.internal`, single-label names, and any name whose suffix is not in the Public Suffix List (`utopia_domains::Domain::is_known`).
- `public_address` (`:116-170`) refuses private, loopback, link-local, multicast, documentation and broadcast IPv4, CGNAT (`100.64/10`), IETF assignments (`192.0.0.0/24`), the 6to4 relay anycast, benchmarking (`198.18/15`) and `240/4`; IPv6 refuses unspecified, loopback, unique-local, link-local, site-local, `64:ff9b::/96`, `64:ff9b:1::/48`, `100::/64`, Teredo, documentation and 6to4. IPv4-mapped (`::ffff:0:0/96`) and the deprecated IPv4-compatible `::/96` range are refused outright rather than judged as IPv6.
- `resolve_address` (`:175-196`) refuses a private literal, resolves a name through a public DNS-over-HTTPS resolver (`https://cloudflare-dns.com/dns-query`, `:33`), and refuses **every** answer if any of them is non-public. A name that does not answer yields `Refusal::Unresolved`, matching the reference: validation accepts it, a dial must refuse it.
- `pin` (`:198-219`) returns the checked address in the URL plus the original authority for the `Host` header, so the destination cannot change between the check and the request.

**Where it is wired.** `migrations/providers.rs` uses the helper for the Appwrite endpoint, the Supabase endpoint and the Supabase `databaseHost`: `destination` (`:259-278`) and `destination_host` (`:283-302`). A resolved-private address is a 400 `general_argument_invalid` naming the address; an unresolved name is deferred to the connection path, which must call `pin`/`resolve_address` again. Provider outbound remains disabled, so these checks run before the 501 or the honest failed job; no connection is made to the resolved address.

**Residual (flagged).**

- `webhooks/url.rs` and `avatars/generated.rs` still use only the syntactic check. Their owners need one call each:
  - `webhooks/url.rs:81` — make `deliverable` return the checked destination (`outbound::pin(url).await.ok()` after the existing `public_host` test), call it at `webhooks/delivery.rs:293`, and build the request at `webhooks/delivery.rs:386` from `destination.url` with `destination.host` as the `Host` header.
  - `avatars/generated.rs` — after `public_url(current.as_str())` in `fetch` (currently `:1089-1104`) and after the final-URL check in `screenshot_destination` (currently `:929-950`), call `outbound::pin(&valid).await.ok()?` and send to the pinned URL.
- The Workers `fetch` API has no connect hook and does not let a request set `Host` or TLS SNI, so the pinned URL is only directly usable for plaintext requests or through a platform address override. For an `https` destination the pin is a checked answer that the dial path must enforce where its transport allows it; `Pinned` documents this. The runtime limitation, not the policy, is why the reference's connect-time check cannot be reproduced exactly in this repository.
- The resolver address is a constant. `providers::create`/`report` receive no `Env`, so `_APP_DNS_EXTERNAL` (the reference's resolver setting) cannot be read from this module; a future wiring that passes `Env` should use it instead.
- A host that resolves only through the local network no longer resolves at all (the resolver is public), which is intended.

**Owner/file:** `crates/fullboard/worker/src/outbound.rs`; `crates/fullboard/worker/src/webhooks/url.rs:81` and `crates/fullboard/worker/src/avatars/generated.rs` for the two remaining call sites.

---

## 11. Low — S3 signed-header rules / unsigned payloads

**Status: Fixed.**

**What changed.** `s3/auth.rs:133-145` now requires:

- a non-empty 64-char lowercase hex signature;
- `host` in `SignedHeaders` for **both** header-signed and presigned requests;
- `x-amz-content-sha256` in `SignedHeaders` for header-signed requests;
- `SignedHeaders` to be sorted and duplicate-free.

`verify_signed_amz_headers` (`:270-284`) requires every `x-amz-*` header except `x-amz-content-sha256` to be signed (the content hash itself is mandatory in `SignedHeaders`). `verify_payload` (`:287-302`) now requires `x-amz-content-sha256` to be the lowercase sha256 hex of the actual body; empty, `UNSIGNED-PAYLOAD` and every `STREAMING-*` literal are rejected for header-authenticated requests. `s3.rs:1827-1844` still contains the unsigned `aws-chunked` decoder, but a header-signed request can no longer reach it with an unbound body.

**Proof.** `s3-gateway-proof.mjs:558-605` covers `UNSIGNED-PAYLOAD`, a missing `host`, and a missing `x-amz-content-sha256`; all return 403. The proof does not yet exercise a `STREAMING-*` header-signed request, so that rejection is code-verified only.

**Residual / new issue.** Presigned requests intentionally canonicalise the payload as `UNSIGNED-PAYLOAD` (`s3/auth.rs` presigned branch), so a presigned PUT does not bind its body. That is the documented AWS presigned form and the review asked to keep it; the URL expiry cap (15 min skew, 7-day maximum) limits the window. No new bypass found.

**Owner/file:** `crates/fullboard/worker/src/s3/auth.rs:287-302`, `crates/fullboard/worker/src/s3.rs:1827-1844`.

---

## 12. Low — migrations IPv4-mapped IPv6 host bypass

**Status: Fixed.**

**Code path.** The literal/address checks moved to the shared `crates/fullboard/worker/src/outbound.rs` in the second pass. `public_host` (`:89-114`) strips `[`/`]`, trims the trailing dot, lowercases, and parses the result as `IpAddr` before the label fallback. `public_address` (`:116-170`) handles IPv4 and IPv6 separately; the IPv6 branch refuses loopback, unspecified, multicast, unique-local, link-local and site-local, and refuses the whole IPv4-mapped `::ffff:0:0/96` range outright (`:159-161`), so `::ffff:127.0.0.1`, `::ffff:7f00:1`, `::ffff:a00:1` and `::ffff:10.0.0.1` can never pass as IPv6. The deprecated IPv4-compatible `::/96` range is refused by the following check (`:162-164`). This is stricter than the first pass, which recursed through `to_ipv4_mapped()` and admitted a mapped *public* IPv4; the reference `PublicInternet` refuses the mapped range entirely.

**Proof.** `migrations-api-proof.mjs:907-944` submits `https://[::ffff:127.0.0.1]/v1`, `https://[::ffff:7f00:1]/v1`, `https://[::ffff:a00:1]/v1` and a Supabase `databaseHost` of `::ffff:10.0.0.1`; all return `400 general_argument_invalid`. The report case now sends its credentials in the header so the address refusal is the one being asserted. Scenario: `mapped_address_rejected`.

**Residual / new issue.** Provider outbound is still disabled, so this path remains dormant in production (`providers.rs:199-204` returns 501).

---

## 13. Low — VCS OAuth redirect/state hardening

**Status: Fixed**, with one PKCE coverage note.

**Code path.**

- `authorize_redirect` validates both `success` and `failure` through `registered_redirect` before signing (`vcs.rs:1401-1410`); `registered_redirect` requires an `http(s)` URL on a deployment host (`:1326-1340`, `http.rs:7-23`).
- The signed `State` includes the provider (`vcs.rs:1172-1180`, payload at `:1203`), and the callback rejects a state minted for a different provider (`:1533-1539`).
- The callback re-validates the signed success/failure URLs before using them as a `Location` (`:1540-1548`).
- PKCE is generated and stored for GitLab and Gitea (`pkce_enabled` `:1342-1344`, `store_pkce` `:1352-1366`), added to the authorize URL (`:1448-1462`), consumed once in the callback (`:1591-1597`), and sent as `code_verifier` in token exchange (`:2127-2189`).

**Proof.** `vcs-proof.mjs:794-832` asserts:

- GitHub authorize works and has no PKCE parameters;
- `success=https://evil.example/phish` returns `400 general_argument_invalid`;
- GitLab authorize includes `code_challenge_method=S256` and a challenge of at least 43 characters;
- a GitHub state presented to the GitLab callback returns `400 general_argument_invalid`.

Scenario: `authorize_state_pkce_and_redirect_hardening`.

**Residual / new issue.** `pkce_enabled` excludes Bitbucket (`vcs.rs:1342-1344`), so the Bitbucket authorization-code flow still has no PKCE. The review named GitLab/Gitea/Bitbucket; the port only added PKCE where the providers were treated as supporting it. If Bitbucket supports PKCE, this sub-item remains open. GitHub uses the App installation flow, not an authorization-code flow, so its exclusion is expected. The proof does not cover Bitbucket PKCE.

**Owner/file:** `crates/fullboard/worker/src/vcs.rs:1342-1344` for the Bitbucket note.

---

## 14. Low — VCS webhook body buffered before the size limit

**Status: Fixed.**

**Code path.** `vcs.rs:4374-4395` `read_limited_body` now:

1. parses `Content-Length` and returns `413 general_payload_too_large` before reading if it exceeds the cap (`:4375-4379`);
2. otherwise streams the body and checks each chunk against the remaining budget (`:4381-4393`), so a missing/lying `Content-Length` is still bounded.

The events handler calls it with `MAX_WEBHOOK_BYTES = 1_048_576` (`vcs.rs:36`, `:4336`) **before** signature verification (`:4340`) and before UTF-8 conversion/parsing (`:4355`).

**Proof.** `vcs-proof.mjs:874-879` posts a 1,048,577-byte unsigned GitHub body and asserts `413`. Scenario: `webhook_body_size_enforced_before_buffering`.

---

## 15. Low — webhook 3xx responses were marked delivered

**Status: Fixed.**

**Code path.** `webhooks/delivery.rs:384-403` now treats **any** status `>= 300` as `Outcome::Failed`, records the status and (bounded) response body, and leaves the delivery pending for retry. Only statuses `< 300` reach `Outcome::Delivered` (`:405`). `RequestRedirect::Manual` remains at `:378`, so the payload is not forwarded to the redirect target.

**Proof.** `webhooks-proof.mjs:518-531` configures a webhook that returns `302`, then asserts the delivery row is `pending`, `response_status = 302`, the log matches `Status code: 302`, and the webhook remains enabled. Scenario: `redirect_is_a_delivery_failure`.

---

## 16. Low — avatar SVG responses lacked a restrictive CSP

**Status: Fixed.**

**Code path.** `avatars/generated.rs:485-493` serves sanitized favicon SVG with `Content-Security-Policy: default-src 'none'; sandbox` in addition to the existing `X-Content-Type-Options: nosniff` from `picture()`.

**Proof.** `avatars-proof.mjs:450-459` requests a favicon whose page contains a `<script>`/`onclick` SVG, asserts `content-type: image/svg+xml`, and asserts the exact CSP header. The same block asserts the sanitizer removed the script/handler.

**Residual / new issue.** The header is applied only to the favicon SVG path in this module. Storage-delivered SVG already uses `Content-Disposition: attachment` and a CSP (`storage/files/delivery.rs:182-203`); the notifications logo is server-generated static SVG (`notifications.rs:698-702`) and is not attacker-controlled.

---

## 17. Low — public avatar fetches have no rate limit and a 10 MB decode budget

**Status: Partially fixed.** Re-read in the second pass; the file is owned by a concurrent change and was not modified.

**What changed.** `avatars/generated.rs:178-223` adds a fixed-window quota backed by `platform_auth_attempts`, keyed by project + route + hashed caller address, 60 requests per 60 s (`RATE_LIMIT`/`RATE_WINDOW_MS`, `:42-43`). It is applied to `image`, `favicon` and `screenshot` before dispatch (`:117-121`). The response is `429 general_rate_limit_exceeded` with `Retry-After`, `X-RateLimit-*` headers (`:212-221`). Only the edge-provided `cf-connecting-ip` keys the bucket; `X-Forwarded-For` is ignored and requests without the edge header share one bucket (`:179-186`). The decode path also caps a source image at 8 megapixels (`DECODE_PIXELS`, `:40`, checked at `:262-264`).

**Proof.** `avatars-proof.mjs:770-811` has two scenarios: rotating `X-Forwarded-For` for 61 requests still returns 429 on the 61st (`rate_limit_ignores_forwarded_for`), and 61 screenshot requests from the same `cf-connecting-ip` return 429 on the 61st with `X-RateLimit-Limit: 60` (`rate_limit`).

**Residual / new issue.**

- There is still no explicit cap on concurrent decode work and no caching/allowlisting; the 10 MB fetch limit and 8 MP source cap remain (`:38`, `:262-264`). A distributed attacker can still consume substantial CPU/memory within the quota.
- Requests without `cf-connecting-ip` share the `direct` bucket, so on a non-Cloudflare deployment one client can exhaust the common quota for all direct clients (a DoS, not a bypass).

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:178-223`.

---

## 18. Low — migration provider credentials in GET query strings

**Status: Fixed.**

**Code path.** `migrations/providers.rs:63-88` lists every provider source parameter (`endpoint`, `projectID`/`projectId`, `key`/`apiKey`, `serviceAccount`, `databaseHost`, `subdomain`, `region`, `adminSecret`, `database`, `username`, `password`, `port`). Both routes refuse the request when any of them appears in the query string (`query_source_param`, `:305-308`) and answer the reference validation error — 400 `general_argument_invalid`, `Invalid \`{field}\` param…` — with a message naming the two accepted channels (`query_source_param_error`, `:310-319`). The value is not read.

- `create` (`:143-178`) checks the query before parsing the body, then reads credentials only from the JSON body (`validate`, `:207-254`).
- `report` (`:184-205`) reads credentials only from the `x-appwrite-migration-credentials` header, a JSON object (`credentials`, `:321-332`). A missing header produces the reference per-field validation error; a malformed or oversized (> 65,536 bytes) header is a 400 `general_argument_invalid`.
- A validated report still returns the unchanged 501 `general_service_unsupported` message (`:199-204`).

**Proof.** `migrations-api-proof.mjs` scenario `provider_credentials_post_only` (`:1183-1241`): a report with `endpoint`/`projectID`/`key` in the query is a 400 naming the query string; a report with no credentials is the reference `Invalid \`endpoint\` param`; the same report with the header is the 501; a private endpoint in the header is a 400; an invalid `projectID` in the header names `projectID`; and a `POST /migrations/appwrite` with credentials in the query is a 400 both with and without a body. The body-only positive is scenario `external_provider_status` (`:553-592`). Scenario `mapped_address_rejected` (`:907-944`) now sends its report credentials in the header so the mapped-address refusal is actually exercised.

**Residual / compatibility (flagged).**

- The report routes are registered for **GET only** (`migrations.rs:132`). The header is therefore the documented report channel; a POST body for reports would need `Route::lookup` to also match `(Method::Post, provider.report_path())`, which is outside this change.
- This is a deliberate deviation from the reference API, whose `getAppwriteReport`/`getFirebaseReport`/`getNHostReport`/`getSupabaseReport` take these values as GET query parameters. The generated SDKs and `tests/e2e/Services/Migrations/MigrationsBase.php` still use the query form, so those calls now receive the 400. The SDK spec (and the reference e2e lane, if it is meant to run against this Worker) must move the parameters to the header, or the routes to POST, before a release that includes this change.

**Owner/file:** `crates/fullboard/worker/src/migrations/providers.rs`; SDK spec owners for the report methods.

---

## 19. Low — screenshot errors return internal detail

**Status: Fixed.**

`avatars/generated.rs:821-840` no longer formats `error.to_string()` or the upstream status into the response; every branch passes a fixed category (`the screenshot service is unavailable`, `… rejected the request`, `… returned no image`). `screenshot_failed` (`:921-923`) documents that transport errors and upstream bodies are never echoed, and emits only `Screenshot generation failed: {category}.` The redirect-chain and unreachable-page messages were already fixed.

**Proof.** `avatars-proof.mjs:548-571` asserts the browser-redirect failure is `404 avatar_remote_url_failed`; the fixture does not yet assert the exact message for a transport failure, so this is code-verified.

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:821-840`, `:921-923`.

---

## 20. Low — migration import read the whole object before the 20 MB limit

**Status: Fixed.**

**Code path.** `migrations/transfer.rs:893-921` `read_object` now:

- `bucket.head(key)` and checks `head.size()` against `stored_limit()` **before** `bucket.get` (`:895-900`);
- checks the streamed length again after `body.bytes()` (`:910-912`);
- opens/decrypts the envelope if present (`:901-916`);
- rejects plaintext above `IMPORT_LIMIT = 20_000_000` (`:917-919`).

`stored_limit` (`:29-31`) adds the envelope overhead for the maximum plaintext, so an encrypted 20 MB import is accepted while a larger object is rejected before materialization.

**Proof.** `migrations-api-proof.mjs:843-880` creates a 20,100,000-byte R2 object, inserts the storage row, starts an import, and asserts the job is `failed` with `exceeds the 20000000 byte limit`. Scenario: `import_size_bound`.

---

## New bugs and residual bypasses introduced or left by the fixes

No fix introduced a new cross-tenant or authentication bypass. The following are the remaining gaps, ordered by impact:

1. **Screenshot subresource SSRF (Finding 4).** Top-level redirects are now worker-validated and the browser POST uses `RequestRedirect::Error`, but the browser service still resolves and fetches subresources and performs a second DNS resolution. The only control there is the `allowRedirects:false` field and deployment policy, neither of which is enforced in this repository. A deployment that exposes the browser service on a network with metadata/internal services remains exposed.
2. **Avatar resource exhaustion (Finding 17).** The quota and 8 MP decode cap are in place, but there is no explicit concurrency cap or cache. Requests without `cf-connecting-ip` share one `direct` bucket, so a non-Cloudflare deployment can have its common quota exhausted by one client.
3. **Export policy edge (Finding 6).** If the default bucket is `encryption=true` but the instance key is removed later, exports are written plaintext with `encryption:false`; normal uploads fail closed. The bucket policy is not honored by the export path.
4. **VCS session predicate divergence (Finding 7).** The inline SQL omits the `teamInternalId`/project-team binding from `project::GRANTED`. It requires an explicit `$permissions` grant for the same team, so this is not a cross-tenant path, but it is weaker than the shared predicate.
5. **Receipt lock is project-scoped, not provider-scoped (Finding 9).** `vcs.rs:1905` keys the one-time lock on `receipt-<sha256(full receipt)>` in the project-scoped `platform_vcs_state_locks` table. Provider signature separation makes cross-provider replay impractical, and `exp` is now required, but the recommended provider binding was not added.
6. **Webhook delivery depends on the Cron Trigger (Finding 5).** `events.rs:54` is the only drain call. A deployment without the scheduled handler will never deliver. The 20 s budget is checked before the next claim, so a pass can exceed it by one 15 s delivery.
7. **Provider report contract change (Finding 18).** The report now rejects the reference GET-query credentials. The SDK methods and the PHP e2e suite that still send them receive a 400 until the SDK spec (or the route registration) moves to the header.
8. **DNS pinning is check-time only on Workers (Finding 10).** `outbound::pin` returns the checked address, but the Workers `fetch` API cannot set `Host`/SNI or a connect hook, so an `https` destination cannot be forced to that address in this runtime. The migration provider dial is disabled, so this is not reachable today; the webhook and avatar owners must decide between a plaintext-only pin or a deployment-provided address override.

Operational note: rejecting the placeholder key also makes objects already encrypted with `your-secret-key` unreadable (500 on delivery). This is fail-closed and intentional, but it needs an upgrade note for any deployment that used the default `.env` value.

## Proof inventory and runtime status

| Proof file | Scenarios relevant to this review | Recorded pass? |
|---|---|---|
| `crates/fullboard/migration/fixtures/vcs-proof.mjs` | cross-project installation denial; foreign-console admin denial on 12 routes; limited-developer `$permissions`; authorize/PKCE/open-redirect/state; provider redirects; webhook body cap; Entire token `exp`/`iat` | No run log committed |
| `crates/fullboard/migration/fixtures/storage-encryption-proof.mjs` / `.md` | `placeholder_key_rejected` plus 11 envelope scenarios | `docs/release-notes.md:46` records 12 scenarios verified |
| `crates/fullboard/migration/fixtures/s3-gateway-proof.mjs` | valid header-signed and presigned requests; invalid signature; unsigned `x-amz-*`; `signed_header_rules` | No run log; `docs/release-notes.md:48` says runtime re-verification is still required |
| `crates/fullboard/migration/fixtures/avatars-proof.mjs` | private destinations; screenshot redirects; `allowRedirects:false`; rate limit; SVG CSP | No run log committed |
| `crates/fullboard/migration/fixtures/webhooks-proof.mjs` | no drain on read; scheduler delivery; query redaction; transport redaction; 3xx failure | No run log committed |
| `crates/fullboard/migration/fixtures/migrations-api-proof.mjs` | encrypted import; encrypted export round trip; import size bound; mapped address rejection; `provider_destination_policy`; `provider_credentials_post_only` | No run log committed |
| `crates/fullboard/worker/src/s3/auth.rs` `#[cfg(test)]` | AWS header-signed and presigned vectors; hex comparison | Unit tests exist; not run in this pass |

## Verification limits

- The first pass did not build the Worker, run `cargo test`, start Miniflare, or execute any proof; the proof fixtures are cited as **assertions**, not as executed results.
- The second pass ran `cargo +1.99.1 check -p fullboard-worker --offline` (with `CARGO_TARGET_DIR=/tmp/opencode/security-target`) and `rustfmt +1.99.1 --check` on `outbound.rs` and `migrations/providers.rs`. Rustfmt passes. The crate check does not pass because of unrelated in-flight errors in `alerts/evaluate.rs`, `database_queries.rs`, `messaging/dispatch/network.rs`, `mqtt.rs`, `mqtt/packet.rs`, `oidc_mock/token.rs`, `vcs.rs` and `vcs/jobs.rs`; the compiler reports **no** diagnostic in either changed file, and the new module is compiled (its errors appeared before the fixes below were applied).
- The working tree was moving during both passes (`HEAD` changed and other files were edited while this document was written). Re-run the line references against the commit you intend to merge; `avatars/generated.rs` moved ~65 lines between passes.
- The browser service is outside this repository; Finding 4 cannot be closed from this tree alone.
- A static fix is not a verified fix. The VCS admin grant, S3 SigV4 comparison, placeholder-key rejection and the remaining proof scenarios still need a disposable runtime run before merge sign-off.

## Open items

| # | Status | Severity | Owner / file | Why it is open |
|---|--------|----------|--------------|----------------|
| 4 | Partially fixed | High (conditional) | `crates/fullboard/worker/src/avatars/generated.rs` (owned by a concurrent change; browser call around `:929-950`, fetch around `:1089-1118`); browser-service deployment | Subresource fetches and the browser's second DNS resolution are not validated; `allowRedirects:false` is advisory. The worker fetch itself can now call `outbound::pin` |
| 10 | Partially fixed | Medium (conditional) | `crates/fullboard/worker/src/outbound.rs` (done); `crates/fullboard/worker/src/webhooks/url.rs:81` + `webhooks/delivery.rs:293`, `:386`; `crates/fullboard/worker/src/avatars/generated.rs` | Provider destinations are resolved and pinned; the webhook and avatar call sites still use the syntactic check only |
| 17 | Partially fixed | Low | `crates/fullboard/worker/src/avatars/generated.rs:178-223` | No concurrency cap or cache; requests without `cf-connecting-ip` share one quota bucket |
| 6 | Residual | Low | `crates/fullboard/worker/src/migrations/transfer.rs:1556-1561`, `:1621` | Plaintext export if the bucket says `encryption=true` but the key was removed after bucket creation |
| 7 | Residual | Low | `crates/fullboard/worker/src/vcs.rs:481-504` vs `crates/fullboard/worker/src/project.rs:84-94` | Inline session predicate omits the `teamInternalId` / project-team binding |
| 9 | Residual | Low | `crates/fullboard/worker/src/vcs.rs:1903-1908` | Receipt lock remains project-scoped rather than provider-scoped; receipt path has no proof scenario |
| 5 | Residual | Low | `crates/fullboard/worker/src/events.rs:54`; `crates/fullboard/worker/src/webhooks/delivery.rs:34-35` | Delivery requires the Cron Trigger; budget can overshoot by one 15 s delivery |
| 13 | Residual | Low | `crates/fullboard/worker/src/vcs.rs:1342-1344` | Bitbucket authorization-code flow has no PKCE; provider support not established in-tree |

**Closed in the second pass:** #18 (provider credentials are no longer read from a query string; the report takes them from `x-appwrite-migration-credentials` and the 501 is unchanged) and the provider half of #10.
