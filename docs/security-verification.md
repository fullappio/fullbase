# Security Verification — Worker Modules Security Review

- **Date:** 2026-11-25 (re-verification pass; first pass 2026-11-24)
- **Review under verification:** [`docs/security-review.md`](security-review.md)
- **Snapshot:** working tree at `2bef6fc8cd` (2026-11-25T00:31Z) plus ~50 uncommitted entries, read at 2026-11-25T01:05Z. Another session was editing and committing in this tree throughout the pass: `HEAD` moved from `ed07d68f11` to `2bef6fc8cd`, and `vcs.rs`, `webhooks/delivery.rs`, `avatars/generated.rs`, `http.rs`, `lib.rs` and every proof fixture changed between two reads minutes apart. **Worker line numbers below were generated at 01:05Z and are not stable.** Every citation therefore names the symbol and quotes the code next to it; grep the quote to re-anchor. Fixture references name the scenario and quote the assertion instead of a line, for the same reason.
- **Scope:** `crates/fullboard/worker/src/{vcs.rs,vcs/**,access.rs,project.rs,s3/**,s3.rs,storage/files/encryption.rs,storage/files/{upload,delivery,multipart}.rs,avatars/generated.rs,webhooks.rs,webhooks/**,migrations.rs,migrations/**,outbound.rs}` plus the proof fixtures under `crates/fullboard/migration/fixtures/`.
- **Method:** read-only static verification of the current tree, reading each call path (not only the changed hunk), plus inspection of the proof fixtures and the release notes. One build was attempted: `cargo +1.99.1 check --target wasm32-unknown-unknown -p fullboard-worker` failed on 16 errors in files **outside** this review's scope (`project/model.rs`, `database_queries.rs`, `project/compute/remote.rs`, `messaging/dispatch/network.rs`, `compute_builds/artifacts.rs`) while the other session was mid-edit. A native `cargo test --lib` cannot run either: the crate is `cdylib`-only and the native test build fails on target-specific code. No bundle was produced, no fixture ran, and no HTTP/S3/OAuth/provider request was made. No code, configuration, migration, RFC or other document was changed; this file is the only artifact.
- **Runtime status:** **not re-verified in this pass; bundle pending.** Every "Fixed" below is source-verified only. The proof fixtures assert the behaviour but no run log for the new or updated scenarios is committed, and a bundle could not be built at snapshot time. What the documents still say about runtime proof: `docs/release-notes.md:61` (S3 SigV4 runtime re-verification required), `:115` (VCS admin-mode finding), `:116` (S3 fix), `:208` and `:216` (VCS/S3/storage fixes need a disposable runtime test). The only recorded pass covering a reviewed fix remains the storage-encryption proof (`docs/release-notes.md:59`: 12 scenarios, including rejection of the placeholder key).

Status legend:

- **Fixed** — the reviewed defect is absent in the current source and no bypass was found in the changed path. Runtime evidence is called out separately.
- **Partially fixed** — the main path is closed but a residual bypass, trust boundary or coverage gap remains.
- **Open** — the reviewed defect is still present, or no fix exists in the tree.
- **Not reproducible** — the reported defect could not be reproduced from the source.

## Summary

| # | Severity | Area | Status | Key evidence |
|---|----------|------|--------|--------------|
| 1 | Critical | VCS `mode=admin` cross-tenant | **Fixed** | `vcs.rs:457-484` (`if access::admin_mode`, `AND {GRANTED}`); `project.rs:76-109`; scenario `vcs_project_membership_and_permissions_required` |
| 2 | High | Storage encryption placeholder key | **Fixed** | `storage/files/encryption.rs:95-105` (`value != "your-secret-key"`); scenario `placeholder_key_rejected` |
| 3 | High | S3 SigV4 hex/raw comparison | **Fixed** (runtime pending) | `s3/auth.rs:187-190` `hex_encode`; `:135-143` shape check; AWS vectors `:526-577` |
| 4 | High (conditional) | Avatar screenshot SSRF/redirect/rate limit | **Partially fixed** | `avatars/generated.rs:770-774`, `825-828`, `839`, `870-887`, `929-979`, `120-126`/`178-223` |
| 5 | Medium | Webhook synchronous drain | **Fixed** | `webhooks/delivery.rs:261-289`, `events.rs:82`, `wrangler.toml:64`; `assert.equal(outbound.length, beforeRequest, "a read request drained webhook deliveries")` |
| 6 | Medium | Migration export encryption | **Fixed** | `migrations/transfer.rs:1526-1605`, `:1545-1550`, `:1566-1583`; scenarios `encrypted_import`, `encrypted_export_round_trip` |
| 7 | Medium | VCS session `$permissions` | **Partially fixed** | `vcs.rs:496-537` vs `project.rs:76-109`; scenario `vcs_project_membership_and_permissions_required` |
| 8 | Medium | Webhook log redaction | **Fixed** | `webhooks/delivery.rs:128-151`, `204-222`, `224-226`, `485`; scenario `retry_failure_accounting_and_pause` |
| 9 | Medium | VCS provider redirects / receipt `exp` | **Fixed** (receipt untested) | `vcs.rs:1096-1132` (`:1110` manual redirect, `:1121` 3xx), `2559-2625` (`:2601` `exp`) |
| 10 | Medium (conditional) | Outbound destination DNS pinning | **Partially fixed** | `outbound.rs:96-121`, `123-175`, `178-199`, `201-217`; wired only at `migrations/providers.rs:259-302`; `webhooks/url.rs:44-84` and `avatars/generated.rs:1040-1055` unchanged |
| 11 | Low | S3 signed-header rules | **Fixed** | `s3/auth.rs:135-143`, `157-164`, `249-266`, `270-279`, `287-293`; call `s3.rs:295`; scenario `signed_header_rules` |
| 12 | Low | Migration IPv4-mapped IPv6 | **Fixed** | `migrations/providers.rs:283-302` → `outbound.rs:123-175`, `:219`; scenario `mapped_address_rejected` |
| 13 | Low | VCS OAuth state/redirect/PKCE | **Fixed** (Bitbucket note) | `vcs.rs:1431-1445`, `1513-1520`, `1652-1657`, `1662-1669`, `1447-1449`, `1525-1532`, `1711` |
| 14 | Low | VCS webhook body buffering | **Fixed** | `vcs.rs:4441-4469`, `4504-4525` (`:4461` bounded read, `:4465` signature); scenario `webhook_body_size_enforced_before_buffering` |
| 15 | Low | Webhook 3xx marked delivered | **Fixed** | `webhooks/delivery.rs:455-483` (`:461` `status >= 300`); scenario `redirect_is_a_delivery_failure` |
| 16 | Low | Avatar SVG CSP | **Fixed** | `avatars/generated.rs:519`; scenario `favicon` CSP assertion |
| 17 | Low | Avatar rate limit / decode budget | **Partially fixed** | `avatars/generated.rs:120-126`, `178-223`, `:40`, `:265`; scenarios `rate_limit`, `rate_limit_ignores_forwarded_for` |
| 18 | Low | Migration provider credentials in GET | **Fixed** | `migrations/providers.rs:63-79`, `143-162`, `184-203`, `305-345`; scenario `provider_credentials_post_only` |
| 19 | Low | Screenshot error detail | **Fixed** | `avatars/generated.rs:870-901`, `952-958`, `983-985`; scenario `screenshot_redirects` error assertions |
| 20 | Low | Migration import read limit | **Fixed** | `migrations/transfer.rs:881-909`, `29-30`; scenario `import_size_bound` |

**Counts:** 16 Fixed, 4 Partially fixed, 0 Open, 0 Not reproducible.

`docs/release-notes.md:17` still prints the previous matrix (**16 fixed, 2 partial, 2 open**). That line is now stale: finding 18 moved to Fixed and finding 10 moved from Open to Partially fixed (`release-notes.md` is not edited by this pass).

## What changed since the previous snapshot

Only the items that moved; the rest of the previous text still holds.

1. **Finding 10:** `crates/fullboard/worker/src/outbound.rs` is new. It carries the reference `PublicInternet` policy: `public_host` / `public_address` (`:96-175`), a DNS-over-HTTPS resolution step against `cloudflare-dns.com` (`:178-199`) and a `pin` that rewrites the URL host to the checked address (`:201-217`). It is wired **only** into `migrations/providers.rs` (`:259-302`); its module comment (`outbound.rs:18-29`) says the webhook and avatar paths still need the call.
2. **Finding 18:** provider credentials left the query string. `report` now reads `x-appwrite-migration-credentials` (`providers.rs:63`, `:321-345`); any source parameter still present in the query is refused with `general_argument_invalid` on both `create` and `report` (`:143-162`, `:305-322`).
3. **Finding 8:** `printable_url` also strips query and userinfo when `Url::parse` fails (`delivery.rs:128-151`), closing the legacy/corrupt-row residual from the previous pass.
4. **Finding 5:** the drain budget is `BUDGET_MS = 10_000` (`delivery.rs:39`), the only call site is `events.rs:82`, and `PENDING_RETENTION_MS` (`:41`) prunes abandoned rows after 30 days.
5. **Finding 9:** provider `send` now uses `RequestRedirect::Manual` plus an explicit `300..400` refusal (`vcs.rs:1110`, `:1121`) instead of `RequestRedirect::Error`; behaviour is equivalent and the refusal is now visible to the caller as `ProviderFailure::Status`.
6. **Findings 4 / 19:** the screenshot pre-flight is in place — `screenshot_destination` is called at `avatars/generated.rs:825` and defined `:929-979`; the browser POST still carries `allowRedirects:false` (`:839`) with a manual-redirect, 3xx-refusing client (`:870-887`). (A transient read during this pass showed the call missing; three later reads confirmed it present.)
7. **Finding 11:** the S3 proof gained cases the previous pass called code-only: `STREAMING-UNSIGNED-PAYLOAD-TRAILER`, an empty `x-amz-content-sha256`, and a query parameter added after signing.
8. **Findings 12 / 18:** `migrations-api-proof.mjs` gained `provider_destination_policy` (22 endpoints + 7 database hosts, including `169.254.169.254`, `64:ff9b::a00:1`, `2002:7f00:1::`) and `provider_credentials_post_only`; the report cases now send the credentials header instead of query values.
9. **Finding 8 (coverage loss):** the `transport_error_redacted` scenario is no longer present in `webhooks-proof.mjs`; a grep for `Transport error`, `transport-secret-token` and `Client Error` across `crates/fullboard/migration/fixtures` returns nothing. Transport-error redaction is therefore code-verified only.
10. Adjacent, outside these 20 items: `observability` is split into modules and wired from `lib.rs:35` / `http.rs:10-28` (log redaction, `docs/privacy.md` P-20), and `session::headers` withholds `X-Fallback-Cookies` from requests that carry an `Origin` (`session.rs:197-230`, P-21). Neither reopens a reviewed finding.

---

## 1. Critical — VCS `mode=admin` bypasses project membership

**Status: Fixed.**

**Code path.** `vcs.rs:408-538` is the authorization gate for every project-scoped VCS route; the public `callback`/`events` routes are dispatched before it (`vcs.rs:337-345`, `if matches!(self, Self::Callback(_) | Self::Events(_))`). The admin branch no longer trusts `console_proof` alone:

- `vcs.rs:457` `if access::admin_mode(request, &project)?`.
- `vcs.rs:461-466` proves the console session with `project::console_proof`.
- `vcs.rs:467-473` selects the target row with `project::GRANTED`, binding `project`, the proof JSON and the VCS scope list (`vcs.rs:540-542`).
- `vcs.rs:474-479` answers `project_not_found` for a foreign console account, without confirming that the target exists.
- `vcs.rs:478-481` applies `rest_enabled` / VCS service enablement, then returns `Caller { project, actor }`.

`project::GRANTED` (`project.rs:76-109`) is the same predicate used by migrations and reviews. Its session branch requires `s.project_id='console'` and `target.id<>'console'`; a `platform_memberships` row for the console user and the target's `teamId` (`project.rs:85-87`) with `confirmed=1`; `owner`/`admin`/`developer` (or project-prefixed) roles; the target's `$permissions` read grant for that team/role when `$permissions` is present; the `teamInternalId` guard (`project.rs:94-95`); session/user validity; and `status<>'deleting'` (`project.rs:106-109`).

Every later query still uses `caller.project`: `installation_row` (`vcs.rs:595-602`), `installation_for_project` (`vcs.rs:604-611`), `get_installation`, `delete_installation`, and `authorize_redirect` (`vcs.rs:1496`). A foreign console account therefore reaches no installation row.

**Proof.** Scenario `vcs_project_membership_and_permissions_required` in `crates/fullboard/migration/fixtures/vcs-proof.mjs`: it seeds `console-foreign` (member of project B's console team only) and calls twelve project-A VCS routes with `mode=admin`, asserting 401/404, a denial type of `project_not_found`/`general_unauthorized_scope`/`user_unauthorized`, and the absence of every protected field (`assert.equal(denied.body[field], undefined, ...)`). It also asserts the foreign `DELETE` changed nothing, that project B still works for its owner, and that `limited-a` gets `401 general_unauthorized_scope`. Fixture only; no run output is committed.

**Residual / new issue.** No cross-tenant bypass found. The branch reuses `GRANTED` verbatim (same `?1` project, `?2` proof, `?3` scopes). The session branch is covered under finding 7.

---

## 2. High — storage encryption accepts the shipped placeholder key

**Status: Fixed.**

**Code path.** `storage/files/encryption.rs:95-105` filters both the empty value and the shipped placeholder:

```rust
.filter(|value| !value.is_empty() && value != "your-secret-key")?;
```

`master_key` (`:89-93`) returns `None` for that case. The upload path fails closed with `encryption_key_missing` before writing anything (`storage/files/upload.rs:208-209`; the bucket default is `encrypt = policy["encryption"].as_bool().unwrap_or(true)`); the multipart finalize path does the same (`storage/files/multipart.rs:426-427`). `Envelope::open` (`encryption.rs:135-149`) also derives through `master_key_for`, so an object marked with an envelope cannot be decrypted with the placeholder; delivery turns that into the generic decryption 500 (`storage/files/delivery.rs:54-57`).

**Proof.** Scenario `placeholder_key_rejected` in `crates/fullboard/migration/fixtures/storage-encryption-proof.mjs` restarts Miniflare on the same D1/R2 state with `_APP_OPENSSL_KEY_V1=your-secret-key`, creates a bucket that requests encryption, uploads a single file and a multipart first chunk, and asserts `500 general_server_error` with `Encryption key is not configured… _APP_OPENSSL_KEY_V1` and no D1 row. The scenario table and expected output are in `storage-encryption-proof.md:52-57` and its scenario table row for `placeholder_key_rejected`. `docs/release-notes.md:59` records the encryption proof as 12 scenarios verified, including the placeholder case.

**Residual / new issue.** Fail-closed for existing data too: an object already encrypted with the placeholder becomes unreadable after the fix (500 on delivery). That is a data-availability consequence for a deployment that shipped the placeholder, not a bypass; `docs/release-notes.md:143` and `:160` carry the upgrade note. The requested Rust unit test for `master_key` is still absent; the Miniflare proof is the only executable check.

---

## 3. High — S3 SigV4 verification rejected every valid signature

**Status: Fixed** at code level. Runtime re-verification is still pending.

**Code path.** `s3/auth.rs:187-190` hex-encodes the computed HMAC before the constant-time comparison:

```rust
let expected = hex_encode(&hmac_sha256(signing_key.as_slice(), string_to_sign.as_bytes()));
if !constant_time_eq(expected.as_bytes(), signature.as_bytes()) { continue; }
```

`signature` must be 64 lowercase hex characters (`s3/auth.rs:135-143`, `is_sha256_hex`), and `hex_encode`/`constant_time_eq` produce and compare the same form. This matches the 64-character hex sent in `Authorization: … Signature=…` and `X-Amz-Signature=…`.

**Signed-header rules.** `s3/auth.rs:135-143` now requires `host` in `SignedHeaders` for both forms, `x-amz-content-sha256` for header-signed requests, sorted and duplicate-free headers, and a non-empty signature/date. `verify_signed_amz_headers` (`:270-279`) requires every other `x-amz-*` header to be signed. `verify_payload` (`:287-293`) rejects every value that is not the sha256 hex of the body, including `UNSIGNED-PAYLOAD` and every `STREAMING-*` form; `:157-164` refuses those literals before the canonical request is built, and `s3.rs:295` calls `verify_payload` for every non-presigned request after authentication.

**Proof.** Unit tests exercise the AWS S3 “GET Object” header-signed vector (`s3/auth.rs:526-547`), the presigned-URL vector (`:549-562`) and a comparison test that rejects raw-vs-hex and uppercase (`:564-577`). Scenario `signed_header_rules` in `crates/fullboard/migration/fixtures/s3-gateway-proof.mjs` covers `UNSIGNED-PAYLOAD`, `STREAMING-UNSIGNED-PAYLOAD-TRAILER`, an empty `x-amz-content-sha256`, a missing `host`, a missing `x-amz-content-sha256`, an unsigned `x-amz-meta-*` header, and a query parameter added after signing; all return 403. Bad header-signed and presigned signatures, and presigned expiry skew, are asserted in the same file.

**Runtime caveat.** `docs/release-notes.md:61` still says the S3 SigV4 finding needs runtime re-verification. No run log is committed, and no bundle could be built in this pass. Do not treat the fixture as a recorded pass.

**Proof status:** source-only, proof pending bundle (the `#[cfg(test)]` vectors did not run: the crate has no testable lib target and the native test build fails on target-specific code).

---

## 4. High (conditional) — screenshot endpoint can be used as an internal-network SSRF pivot

**Status: Partially fixed.**

**What changed.**

- `avatars/generated.rs:770-774` validates the caller URL with `public_url` and then resolves the **entire top-level redirect chain in the worker** at `:825` before contacting the browser service.
- `screenshot_destination` (`:929-979`) uses `RequestRedirect::Manual`, re-runs `public_url` on every hop, caps the chain at `MAX_REDIRECTS` (`:42`), and returns fixed `avatar_remote_url_failed` messages for non-public hops and too many redirects.
- The browser request is built with the final URL and `allowRedirects: false` (`:839`), so a compliant browser service does not follow a second redirect chain.
- The worker→browser call uses `RequestRedirect::Manual` and refuses a 3xx or non-2xx answer explicitly (`:870-887`).
- The route is rate-limited: `throttle` (`:178-223`) is applied to `image`, `favicon` and `screenshot` before dispatch (`:120-126`), 60 requests per 60 s per project + caller address.

**Proof.** `crates/fullboard/migration/fixtures/avatars-proof.mjs` blocks `10.0.0.5`, `169.254.169.254`, `127.0.0.1` and `localhost` in its outbound stub (`if (host === "10.0.0.5" || host === "169.254.169.254" || ...)`). It asserts private destinations for all three routes (`assert.deepEqual(privateHits, [], "no request reached a private destination")`), that the browser receives `allowRedirects:false` and the validated final URL (`assert.equal(browserConfig.url, "https://site.example.com/page", "the browser receives the validated final URL")`), that a public redirect chain is resolved and the worker sees the final hop, that a browser-service redirect is refused with `Screenshot generation failed: the screenshot service redirected the request.`, and that no private host appears in the error text (`for (const secret of ["10.0.0.5", "9000", "secret", "http"])`).

**Residual bypass (flagged).**

- The worker only controls the top-level document navigation. The browser service still fetches **subresources** (iframes, images, scripts, CSS, fetch/XHR) from its own network position; the code comment at `:835-838` says the deployment must enforce the same private-address block on the browser service's own egress and subresource requests, and that this process cannot inspect them. The repository does not contain that browser-side policy.
- DNS rebinding is still possible: the worker resolves the hostname for its pre-flight GET (`:929-979`) and the browser resolves it again when rendering. A hostname that answers public for the worker and private for the browser is not detected.
- `allowRedirects` is a request field with no in-repo browser contract. If the deployed browser service ignores it, top-level navigation can redirect; the worker only refuses a redirect returned directly to its own POST.
- New (bounded) cost: one screenshot request now makes up to `MAX_REDIRECTS + 1 = 6` worker GETs plus the browser POST, each to an attacker-chosen public host. The rate limit caps this per project + address, but the amplification inside one request is new.

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:770-979` plus the browser-service deployment (`_APP_BROWSER_HOST`).

---

## 5. Medium — webhook delivery ran synchronously inside API requests

**Status: Fixed.**

**Code path.** The request handler (`webhooks.rs:230` `pub async fn respond`) never calls `drain`; the only call site is the Cron Trigger handler, `events.rs:82` (`crate::webhooks::drain(&env, None)`).

- `webhooks/delivery.rs:261-289`: `drain` claims at most `BATCH = 5` (`:38`), stops when `BUDGET_MS = 10_000` (`:39`) has elapsed, and processes each delivery sequentially with a 15 s `AbortSignal` (`DEFAULT_TIMEOUT_MS`, `:30`).
- Because the budget is checked before the next claim (`:267-270`), a pass can overshoot by at most one delivery: **≈ BUDGET_MS + timeout = 25 s**, not the ~75 s noted in the previous pass (the old budget was 20 s).
- `prune` (`:291-325`) removes delivered/failed/skipped rows after 7 days and now removes `pending`/`sending` rows after 30 days (`PENDING_RETENTION_MS`, `:41`), logging the expired count.
- The deployment has a per-minute Cron Trigger (`crates/fullboard/worker/wrangler.toml:64`, `crons = ["* * * * *"]`).

**Proof.** `crates/fullboard/migration/fixtures/webhooks-proof.mjs` invokes `worker.scheduled` for every settle (`const scheduled = async () => { const result = await worker.scheduled({...}) }`) and asserts a read does not drain: `assert.equal(outbound.length, beforeRequest, "a read request drained webhook deliveries")`. Delivery still succeeds through the scheduler. Fixture only; no run output is committed.

**Residual / new issue.** Delivery depends on the Cron Trigger; a deployment without the scheduled handler queues forever. That is a delivery-availability dependency, not an API-request block. Proof status: source-only, proof pending bundle.

---

## 6. Medium — migration exports claimed encryption but were stored as plaintext

**Status: Fixed.**

**Code path.** `migrations/transfer.rs:1526-1605` prepares the export through the storage envelope:

- `ensure_default_bucket` (`:1607-1621`) creates the default bucket with `encryption` reflecting whether an instance key is available, using `ON CONFLICT DO NOTHING`.
- `create_export_file` creates a per-file `Envelope` when `encryption::master_key(env)` is present (`:1545-1550`), encrypts the CSV/JSON bytes, writes the object with `open-ssl-*` custom metadata (`:1552-1557`), records `sizeActual` as the stored (encrypted) length and `encryption: envelope.is_some()` (`:1566-1583`).
- `read_object` (`:881-909`) opens the envelope from R2 custom metadata and decrypts before parsing, so an encrypted upload created by the normal storage path can now be imported. It also checks `head.size()` against `stored_limit()` **before** `bucket.get` (`:883-888`), then checks the streamed length and the plaintext length.

**Proof.** Scenarios `encrypted_import` and `encrypted_export_round_trip` in `crates/fullboard/migration/fixtures/migrations-api-proof.mjs`: the import uploads an encrypted JSON file, asserts the R2 custom metadata contains `open-ssl-cipher`/`open-ssl-key`, asserts the stored bytes do not contain the plaintext marker, downloads and imports it. The export asserts `encryption:true`, `sizeActual > sizeOriginal`, the same custom metadata, non-plaintext bytes, a successful download, and a re-import of the encrypted export.

**Residual / new issue (flagged).** The export chooses encryption from the presence of the master key (`:1545-1550`), not from the default bucket's `encryption` policy. If the bucket was created earlier with `encryption=true` and the key is later removed, `create_export_file` writes plaintext (with `encryption:false` in the file model) while the bucket model still says `encryption=true`. Normal storage uploads fail closed in that state (`upload.rs:208-209`); exports do not. The file model is truthful, but the bucket policy is not applied. This is an edge-case policy gap, not the original “both claim encrypted” defect. Also unchanged: `$permissions` is empty when the actor is empty (`:1561-1565`), the `docs/privacy.md` P-11 concern.

---

## 7. Medium — VCS session authorization skipped project `$permissions`

**Status: Partially fixed.** The `$permissions` check is present; the predicate still diverges from `project::GRANTED`.

**Code path.** `vcs.rs:496-537` uses a single `SessionGrant` query over `platform_projects p`:

- `EXISTS` over `platform_memberships m` for `m.project_id = p.id`, `m.user_id = ?2`, `m.confirmed = 1`;
- allowed roles `owner`, `admin`, `developer` and the project-prefixed forms;
- if `project_metadata.$permissions` is absent, only `owner`/`developer` (and project-prefixed owner/developer);
- if present, an exact `read("team:<m.team_id>/<role>")` grant must exist (`perm.value = 'read("team:' || m.team_id || '/' || role.value || '")'`);
- `grant.granted == 0` returns `general_unauthorized_scope`.

The session itself was already resolved and checked by `session::resolve` (`vcs.rs:483-495`), which covers expiry, invalidation, user enabled, password-reset and factors.

**Proof.** Scenario `vcs_project_membership_and_permissions_required` (same block as finding 1) seeds `limited-a` as a confirmed `developer` in project A whose `$permissions` grants only `read("team:team-a/owner")`, then asserts `GET /vcs/installations` returns `401 general_unauthorized_scope` and no `installations` (`assert.equal(limitedList.body.installations, undefined)`). The owner session still lists four installations.

**Residual / new issue (still open).** The inline SQL differs from `project::GRANTED` in two ways that matter:

1. it does not join `platform_teams` and omits the `teamInternalId` / `team.source_sequence` guard (`project.rs:87`, `:94-95`);
2. it does not require `m.team_id` to equal the project's `project_metadata.teamId` (`project.rs:85-86`).

Consequence: a member of **any** team in the project holding one of the accepted role strings passes, where `GRANTED` would require the membership to be in the project team. Membership roles are caller-supplied strings on team membership creation, so a project member who is not in the project team can get VCS read/write that the other project APIs deny. This is intra-tenant (same project, project-admin-controlled membership), not cross-tenant, hence Low impact. The review recommended reusing `project::GRANTED`; the inline copy was not replaced.

**Owner/file:** `crates/fullboard/worker/src/vcs.rs:496-537` vs `crates/fullboard/worker/src/project.rs:76-109`.

---

## 8. Medium — webhook logs retained URL query values and raw fetch errors

**Status: Fixed.**

**Code path.** `webhooks/delivery.rs:128-135` `printable_url` clears userinfo, **query** and fragment, leaving only origin/path (`url.set_query(None); url.set_fragment(None);`); `:136-151` strips query and userinfo even when `Url::parse` fails (the previous residual), so a corrupt row can no longer leak through. `failure_log` (`:204-222`) writes a fixed `URL:`, `Method:`, optional `Status code:`/body, or `Client Error: {error}`. Transport failures are replaced with the fixed `Transport error` category (`:224-226`) through the `unwrap_or_else` at `:485`; every other `Outcome::Failed` constructed in `step` uses a fixed message, and the 3xx/4xx path deliberately uses `error: String::new()` (`:461-483`).

**Proof.** Scenario `retry_failure_accounting_and_pause` in `crates/fullboard/migration/fixtures/webhooks-proof.mjs` configures a failing webhook with `?token=log-secret`, then asserts the stored log contains the path but neither the signing key nor `log-secret` (`assert.equal(retrying.logs.includes("log-secret"), false, "the URL query value was logged")`). The 3xx log assertion is in `redirect_is_a_delivery_failure`.

**Residual / new issue.**

- The receiver's response body is still logged (capped at 10,000 chars, `LOG_LIMIT`); that is the reference behaviour and the `docs/privacy.md` P-09 concern, not this finding.
- **Coverage regression:** the `transport_error_redacted` scenario that the previous pass cited is no longer in the fixture; transport-error redaction is now code-verified only (the fixed `Transport error` text at `:224-226`). The `console_error!` in `drain` logs the delivery id, project id and a `worker::Error` display; no URL, payload or credential is interpolated there, but the D1 error text itself is not redacted — operator-visible console only.

---

## 9. Medium — VCS provider requests followed redirects with bearer tokens

**Status: Fixed.** Receipt expiry is fixed in code but still has no proof scenario.

**Code path.**

- `vcs.rs:1096-1132` `send` builds every provider request with `RequestRedirect::Manual` (`:1110`) and refuses any `300..400` status explicitly (`:1121`), so a provider redirect fails the request instead of forwarding `Authorization: Bearer …` or the OAuth token-exchange body (which contains the client secret). `Manual` replaced `Error` in this pass; the outcome is the same and the caller now sees `ProviderFailure::Status(status)`.
- `verify_receipt` (`vcs.rs:2559-2625`) requires `exp` and `iat` (`:2601-2602`), rejects `exp <= iat`, caps `exp-iat` at 3600 s, allows 300 s clock skew, and checks `nbf`; the Entire branch additionally checks `aud` and `installation_id` (`:2614-2622`).
- The receipt lock uses `receipt-<sha256(full receipt)>` (`vcs.rs:2024`, `format!("receipt-{}", sha256_hex(receipt.as_bytes()))`), inserted into the project-scoped `platform_vcs_state_locks` table in the same batch as the state claim.

**Proof.** Scenario `provider_redirects_do_not_forward_tokens` turns on a provider redirect to `https://evil.example/token` for the GitHub App token endpoint and asserts the VCS call fails and no request reaches `evil.example`. Scenario `entire_token_requires_exp_iat_and_bounded_lifetime` presents Entire event tokens with missing `exp`, missing `iat`, and an over-long lifetime; all return 401. Scenario `receipt_claim_and_installation_write_are_atomic` covers the receipt claim and installation write. There is still **no** scenario that presents an Origin/Entire **installation receipt** with a missing or expired `exp`.

**Residual / new issue.** Receipt expiry is enforced but the receipt lock remains project-scoped, not provider-bound; provider signature separation (Origin JWKS vs Entire JWKS) makes a cross-provider replay impractical. The receipt path is code-verified only. Proof status: source-only, proof pending bundle.

**Owner/file:** `crates/fullboard/worker/src/vcs.rs:2024` for the project-scoped lock.

---

## 10. Medium / conditional — outbound destination checks are not DNS-pinned

**Status: Partially fixed.** One of three surfaces now resolves and can pin; the two reachable ones do not, and nothing pins at connect time.

**What is now present.**

- `crates/fullboard/worker/src/outbound.rs` implements the reference `PublicInternet` policy: `public_url` (`:83-94`) requires `http(s)`, no userinfo and a public host; `public_host` (`:96-121`) strips brackets and a trailing dot, refuses `localhost`/`.local`/`.internal`, judges IP literals with `public_address`, and requires a public suffix for names; `public_address` (`:123-175`) rejects private, loopback, link-local, broadcast, documentation, CGNAT, benchmarking and reserved IPv4, and the IPv6 forms that carry an IPv4 destination (mapped, compatible, 6to4, Teredo, 64:ff9b translation, site-local, documentation).
- `resolve_address` (`:178-199`) resolves A **and** AAAA through the DoH endpoint `https://cloudflare-dns.com/dns-query` (`:40`) and refuses the destination if **any** answer is non-public; `pin` (`:201-217`) rewrites the URL host to the checked address and returns the original authority for a `Host` header; `normalize_host` is `:219-221`.
- `migrations/providers.rs` uses it for provider endpoints and database hosts (`:259-302`): a private answer is a `400 general_argument_invalid`; an unresolved name is accepted at validation and deferred.

**What is still syntactic.**

- Webhooks: `webhooks/url.rs:44-76` (`public_host`) and `:81-84` (`deliverable`) validate labels and suffixes only. No resolution, no pinning. It does refuse every IP literal (`host.parse::<std::net::IpAddr>().is_ok()` → false), so only names are in play.
- Avatars: `avatars/generated.rs:1040-1055` `public_url` uses `Domain::is_known` plus literal private-range checks; the comment at `:1032-1037` still states the runtime resolves and connects in one step and the answer cannot be pinned. `fetch` (`:1095-1132`) re-validates every redirect hop but never resolves.
- Migrations: `destination()` (`providers.rs:259-278`) resolves at validation time and **discards the pinned URL** (`Ok(url)`); the connect path would have to call `pin` again. Provider outbound is disabled (`report` answers 501, `:184-203`), so no connection exists today.

- **Pin limit.** The Workers `fetch` API has no connect hook and cannot set `Host` or the TLS SNI. The pinned URL (`Pinned`, `outbound.rs:58-63`) is therefore directly usable for plaintext requests or through a transport that takes the address separately (a proxy, or a platform address override); for an `https` destination in this runtime the pin is the checked address the dial path must enforce where its transport allows it. This is a runtime limit, recorded at `outbound.rs:18-24`, not a policy gap in the helper.

**Impact:** a public-looking hostname whose DNS answer becomes loopback/RFC1918/link-local at connect time still passes the webhook and avatar checks. On Cloudflare Workers private-IP fetch destinations are generally blocked, but self-hosted/Workers-for-Platforms and the browser service may differ. The screenshot path is covered in finding 4; the webhook path is project-admin controlled; the avatar image/favicon paths are public and therefore the most attractive.

**New dependency introduced by the fix.** Every migration `create`/`report` call now performs two DoH queries against `cloudflare-dns.com` (`outbound.rs:40`, `:226-245`). A name that does not resolve is accepted at validation and only refused at connect, so the check does not block job creation; if the resolver is unreachable the same deferred path is taken. The refusal message for a name that resolves to a private address includes the resolved address (`Refusal::Address`), which is a minor introspection surface, limited to answers a public resolver already returns.

**Proof.** Scenario `provider_destination_policy` submits 22 private/literal endpoints and 7 database hosts, including `169.254.169.254`, `192.0.0.8`, `198.18.0.1`, `64:ff9b::a00:1`, `2002:7f00:1::`, `fd00::1` and `fe80::1`, and asserts 400 for each; a public literal database host is accepted and the create reaches its honest failed job (provider outbound is disabled; the report is the path that answers 501). There is no fixture for webhook or avatar DNS resolution; `outbound::pin` runs in the provider validation path, but no proof server answers the DoH query, so the pinned-address branch is statically verified only.

**Owner/file:** `crates/fullboard/worker/src/webhooks/url.rs:44-84`, `crates/fullboard/worker/src/avatars/generated.rs:1040-1055`, `crates/fullboard/worker/src/migrations/providers.rs:259-302`.

---

## 11. Low — S3 signed-header rules / unsigned payloads

**Status: Fixed.**

**What changed.** `s3/auth.rs:135-143` requires a non-empty 64-char lowercase hex signature, `host` in `SignedHeaders` for **both** header-signed and presigned requests, `x-amz-content-sha256` in `SignedHeaders` for header-signed requests, and sorted, duplicate-free headers. `verify_signed_headers_present` (`:249-266`) requires every signed header to be present on the request. `verify_signed_amz_headers` (`:270-279`) requires every `x-amz-*` header except `x-amz-content-sha256` to be signed. `verify_payload` (`:287-293`) requires the declared value to be the lowercase sha256 hex of the actual body; `:157-164` refuses `UNSIGNED-PAYLOAD`/`STREAMING-*`/empty before the canonical request is built; `s3.rs:295` calls it for every non-presigned request, after authentication and before the body is used. `s3.rs:1831` now rejects a signed `aws-chunked` body outright (`"Signed aws-chunked payloads are not supported."`), so the unsigned decoder later in the file is unreachable for header-authenticated requests.

**Proof.** Scenario `signed_header_rules` in `s3-gateway-proof.mjs` covers `UNSIGNED-PAYLOAD`, `STREAMING-UNSIGNED-PAYLOAD-TRAILER`, an empty `x-amz-content-sha256` (rejected as a missing signed header, proving the body is not hashed before authentication), a missing `host`, a missing `x-amz-content-sha256`, an unsigned `x-amz-meta-*` header, and a query parameter added after signing; all return 403. All of these are now fixture-verified, not code-only.

**Residual / new issue.** Presigned requests intentionally canonicalise the payload as `UNSIGNED-PAYLOAD`, so a presigned PUT does not bind its body (`s3.rs:295` skips `verify_payload` when `session.presigned`). That is the documented AWS presigned form and the review asked to keep it; the URL expiry cap (15 min skew, 7-day maximum) limits the window. No new bypass found.

**Owner/file:** `crates/fullboard/worker/src/s3/auth.rs:157-164`, `:287-293`, `crates/fullboard/worker/src/s3.rs:295`, `:1831`.

---

## 12. Low — migrations IPv4-mapped IPv6 host bypass

**Status: Fixed.**

**Code path.** The hand-rolled parser was replaced by the shared policy. `migrations/providers.rs:283-302` calls `outbound::public_host(&host)` and then `outbound::resolve_address(&host)`. `outbound::normalize_host` (`:219-221`) trims brackets and a trailing dot and lowercases; `public_host` (`:96-121`) parses the result as `IpAddr` before the label fallback; `public_address` (`:123-175`) rejects IPv4-mapped (`::ffff:0:0/96`), the deprecated IPv4-compatible `::/96`, 6to4, Teredo, 64:ff9b translation, unique-local, link-local, loopback, unspecified, multicast and documentation ranges. `::ffff:127.0.0.1`, `::ffff:7f00:1`, `::ffff:a00:1` and `::ffff:10.0.0.1` are all refused.

**Proof.** Scenario `mapped_address_rejected` submits `https://[::ffff:127.0.0.1]/v1`, `https://[::ffff:7f00:1]/v1`, `https://[::ffff:a00:1]/v1` (create), the same form in the report credentials header, and a Supabase `databaseHost` of `::ffff:10.0.0.1`; all return `400 general_argument_invalid`. The broader `provider_destination_policy` scenario covers the remaining ranges.

**Residual / new issue.** Provider outbound is still disabled, so this path remains dormant in production (`providers.rs:184-203` returns 501). Unit coverage for `public_address` is absent; the fixture is the only executable check.

---

## 13. Low — VCS OAuth redirect/state hardening

**Status: Fixed**, with one PKCE coverage note.

**Code path.**

- `authorize_redirect` validates both `success` and `failure` through `registered_redirect` before signing (`vcs.rs:1513-1520`); `registered_redirect` (`:1431-1445`) requires an `http(s)` URL with a normalized authority (no `@`, no backslash, no control bytes) on a deployment host (`http::registered_redirect`, `http.rs:10-28`).
- The signed `State` includes the provider (`State::create`, `vcs.rs:1519`), and the callback rejects a state minted for a different provider (`:1652-1657`, `if state.provider != provider.key()`).
- The callback re-validates the signed success/failure URLs before using them as a `Location` (`:1662-1669`).
- PKCE is generated and stored for GitLab and Gitea (`pkce_enabled` `:1447-1449`, `pkce_pair` `:1458-1462`, `store_pkce` `:1464-1481`), added to the authorize URL (`:1525-1532`), requires a stored verifier in the callback (`:1711`), is consumed once, and is sent as `code_verifier` in token exchange.

**Proof.** Scenario `authorize_state_pkce_and_redirect_hardening` asserts: GitHub authorize works and has no PKCE parameters (`assert.ok(!githubLocation.includes("code_challenge="))`); `success=https://evil.example/phish` returns `400 general_argument_invalid`; GitLab authorize includes `code_challenge_method=S256` and a challenge of at least 43 characters; a GitHub state presented to the GitLab callback returns `400 general_argument_invalid`.

**Residual / new issue.** `pkce_enabled` excludes Bitbucket (`vcs.rs:1447-1449`), so the Bitbucket authorization-code flow still has no PKCE. The review named GitLab/Gitea/Bitbucket; the port only added PKCE where the providers were treated as supporting it. GitHub uses the App installation flow, not an authorization-code flow, so its exclusion is expected. The proof does not cover Bitbucket PKCE. `registered_redirect` additionally depends on `_APP_CONSOLE_URL`/deployment hosts being configured, or every success/failure URL is refused (fail-closed).

**Owner/file:** `crates/fullboard/worker/src/vcs.rs:1447-1449` for the Bitbucket note.

---

## 14. Low — VCS webhook body buffered before the size limit

**Status: Fixed.**

**Code path.** `vcs.rs:4504-4525` `read_limited_body` now:

1. parses `Content-Length` and returns `413 general_payload_too_large` before reading if it exceeds the cap (`:4505-4510`);
2. otherwise streams the body and checks each chunk against the remaining budget (`:4511-4524`), so a missing/lying `Content-Length` is still bounded.

The events handler calls it with `MAX_WEBHOOK_BYTES = 1_048_576` (`vcs.rs:38`) at `:4461` **before** signature verification (`:4465`) and before UTF-8 conversion/parsing.

**Proof.** Scenario `webhook_body_size_enforced_before_buffering` posts a 1,048,577-byte unsigned GitHub body and asserts `413`.

---

## 15. Low — webhook 3xx responses were marked delivered

**Status: Fixed.**

**Code path.** `webhooks/delivery.rs:461-483` treats **any** status `>= 300` as `Outcome::Failed`, records the status and (bounded) response body, and leaves the delivery pending for retry. Only statuses `< 300` reach `Outcome::Delivered` (`:484`). `RequestRedirect::Manual` remains at `:455`, so the payload is not forwarded to the redirect target.

**Proof.** Scenario `redirect_is_a_delivery_failure` configures a webhook that returns `302`, then asserts the delivery row is `pending`, `response_status = 302`, the log matches `Status code: 302`, and the webhook remains enabled.

---

## 16. Low — avatar SVG responses lacked a restrictive CSP

**Status: Fixed.**

**Code path.** `avatars/generated.rs:519` serves sanitized favicon SVG with `Content-Security-Policy: default-src 'none'; sandbox` in addition to the existing `X-Content-Type-Options: nosniff` from `picture()`.

**Proof.** The `favicon` scenario requests a favicon whose page contains a `<script>`/`onclick` SVG, asserts `content-type: image/svg+xml`, and asserts the exact CSP header (`assert.equal(svg.headers.get("content-security-policy"), "default-src 'none'; sandbox")`). The same block asserts the sanitizer removed the script/handler.

**Residual / new issue.** The header is applied only to the favicon SVG path in this module. Storage-delivered SVG already uses `Content-Disposition` and a CSP (`storage/files/delivery.rs:196`: `sandbox; script-src 'none';` for downloads, `script-src 'none';` for inline); the notifications logo is server-generated static SVG and is not attacker-controlled. No new gap.

---

## 17. Low — public avatar fetches have no rate limit and a 10 MB decode budget

**Status: Partially fixed.**

**What changed.** `avatars/generated.rs:178-223` adds a fixed-window quota backed by `platform_auth_attempts`, keyed by project + route + hashed caller address, 60 requests per 60 s (`RATE_LIMIT`/`RATE_WINDOW_MS`, `:44-45`). It is applied to `image`, `favicon` and `screenshot` before dispatch (`:120-126`). The response is `429 general_rate_limit_exceeded` with `Retry-After`, `X-RateLimit-*` headers. Only the edge-provided `cf-connecting-ip` keys the bucket; `X-Forwarded-For` is ignored and requests without the edge header share one `direct` bucket (`:185-189`). The decode path caps a source image at 8 megapixels (`DECODE_PIXELS`, `:40`, checked at `:265`).

**Proof.** Scenario `rate_limit_ignores_forwarded_for` rotates `X-Forwarded-For` for 61 requests and still gets 429 on the 61st; scenario `rate_limit` sends 61 screenshot requests from the same `cf-connecting-ip` and asserts 429 on the 61st with `X-RateLimit-Limit: 60`.

**Residual / new issue.**

- There is still no explicit cap on concurrent decode work and no caching/allowlisting; the 10 MB fetch limit (`FETCH_LIMIT`, `:39`) and 8 MP source cap remain. A distributed attacker can still consume substantial CPU/memory within the quota.
- Requests without `cf-connecting-ip` share the `direct` bucket, so on a non-Cloudflare deployment one client can exhaust the common quota for all direct clients (a DoS, not a bypass).
- The quota is checked **after** `public_context` (`:111-126`), which resolves a session or a project key. Unauthenticated traffic therefore still costs credential lookups before the 429; the quota protects the fetch/decode step, not the auth step.
- One screenshot request can now perform up to six worker GETs plus the browser POST (finding 4), so a unit of quota is more expensive than before.

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:111-223`.

---

## 18. Low — migration provider credentials in GET query strings

**Status: Fixed.**

**Code path.** `migrations/providers.rs:63-79` defines `CREDENTIALS_HEADER = "x-appwrite-migration-credentials"` and the list of source parameters that must never appear in a URL (`endpoint`, `projectID`/`projectId`, `key`/`apiKey`, `serviceAccount`, `databaseHost`, `subdomain`, `region`, `adminSecret`, `database`, `username`, `password`, `port`).

- `create` (`:143-162`) refuses any of them in the query before reading the body, and continues to take them from the JSON body (the SDK contract).
- `report` (`:184-203`) refuses them in the query, then reads a JSON object from the credentials header (`:321-345`, capped at 65,536 bytes, malformed JSON is `general_argument_invalid`), validates it, and answers `501 general_service_unsupported` because provider outbound is disabled.
- `query_source_param` (`:305-311`) returns the first offending name and `query_source_param_error` (`:310-322`) answers in the reference validation shape with a message that names the field and says credentials are only accepted in the body or the header.

**Proof.** Scenario `provider_credentials_post_only` asserts: a report URL carrying `endpoint`/`projectID`/`key` returns `400` with ``Invalid `endpoint` param`` and “query string”; a report with no credentials returns `400`; a report with the credentials header reaches `501` with “outbound network access”; a private endpoint in the header is `400`; an invalid `projectID` in the header is `400`; a create with the same values in the query returns `400` (both with and without body values).

**Residual / new issue.** This is a deliberate deviation from the reference API, whose report methods take these values as GET query parameters: the generated SDKs and `tests/e2e/Services/Migrations/MigrationsBase.php` still send the query form, so `getAppwriteReport`/`getFirebaseReport`/`getNHostReport`/`getSupabaseReport` now receive the 400 until the SDK spec moves the parameters to the header (or the routes to POST). The report routes are also registered for GET only (`migrations.rs:132`), so the header is the only report channel today; a POST body would need `Route::lookup` to also match `(Method::Post, provider.report_path())`.

The credentials still travel in a request header, which a proxy configured to log headers could capture; the header is not documented as sensitive in the deployment guide. That is a much smaller exposure than a URL (not in access logs by default, not in browser history). The `create` body path is the reference behaviour. No query-string path remains.

---

## 19. Low — screenshot errors return internal detail

**Status: Fixed.**

**Code path.** `avatars/generated.rs:870-901` no longer formats `error.to_string()` or the upstream status into the response; every branch passes a fixed category (`the screenshot service is unavailable`, `… redirected the request`, `… rejected the request`, `… returned no image`). `screenshot_failed` (`:983-985`) documents that transport errors and upstream bodies are never echoed, and emits only `Screenshot generation failed: {category}.` The redirect-chain messages (`:929-979`) are fixed strings chosen by hop type, and the pre-flight transport failure is `the page could not be reached.` (`:952-958`).

**Proof.** The `screenshots` block asserts the browser-redirect failure is `404 avatar_remote_url_failed` with the exact `redirected the request` message; the error-detail block drives a browser 500, a browser transport throw, and a private redirect, and asserts none of `10.0.0.5`, `9000`, `secret` or `http` appears in the body (`for (const secret of [...])`).

**Owner/file:** `crates/fullboard/worker/src/avatars/generated.rs:870-901`, `:952-958`, `:983-985`.

---

## 20. Low — migration import read the whole object before the 20 MB limit

**Status: Fixed.**

**Code path.** `migrations/transfer.rs:881-909` `read_object` now:

- `bucket.head(key)` and checks `head.size()` against `stored_limit()` **before** `bucket.get` (`:883-888`);
- checks the streamed length again after `body.bytes()` (`:897-900`);
- opens/decrypts the envelope if present (`:890-903`);
- rejects plaintext above `IMPORT_LIMIT = 20_000_000` (`:905-907`).

`stored_limit` (`:29-30`) adds the envelope overhead for the maximum plaintext, so an encrypted 20 MB import is accepted while a larger object is rejected before materialization.

**Proof.** Scenario `import_size_bound` creates a 20,100,000-byte R2 object, inserts the storage row, starts an import, and asserts the job is `failed` with `exceeds the 20000000 byte limit`.

---

## New bugs and residual bypasses introduced or left by the fixes

No fix introduced a new cross-tenant or authentication bypass. The remaining gaps, ordered by impact:

1. **Screenshot subresource SSRF (Finding 4).** Top-level redirects are worker-validated and the browser POST uses `RequestRedirect::Manual` with an explicit 3xx refusal, but the browser service still fetches subresources and performs a second DNS resolution. The only control there is the `allowRedirects:false` field and deployment policy, neither enforced in this repository. A deployment that exposes the browser service on a network with metadata/internal services remains exposed.
2. **Outbound DNS policy is one-third landed (Finding 10).** Migrations resolve, but the pinned URL is discarded and the connect path is disabled; webhooks and avatars are still syntactic. The new module's own header says the other two call sites are pending.
3. **VCS session predicate divergence (Finding 7).** The inline SQL omits the project-team binding and the `teamInternalId` guard; a `developer`/`owner` role on any team of the project passes where `GRANTED` denies. Intra-tenant, project-admin-controlled.
4. **Export policy edge (Finding 6).** If the default bucket is `encryption=true` but the instance key is removed later, exports are written plaintext with `encryption:false`; normal uploads fail closed. The bucket policy is not honoured by the export path.
5. **Avatar resource exhaustion (Finding 17).** Quota and 8 MP cap are in place, but there is no concurrency cap or cache; requests without `cf-connecting-ip` share one bucket; the quota does not cover the auth lookup; each screenshot can now cost up to six outbound GETs.
6. **Receipt lock is project-scoped, not provider-scoped (Finding 9).** `vcs.rs:2024` keys the one-time lock on `receipt-<sha256(full receipt)>` in the project-scoped `platform_vcs_state_locks`. Provider signature separation makes cross-provider replay impractical, and `exp` is required, but the recommended provider binding was not added and the receipt path has no proof scenario.
7. **Webhook delivery depends on the Cron Trigger (Finding 5).** `events.rs:82` is the only drain call. A deployment without the scheduled handler never delivers. The 10 s budget plus the 15 s delivery timeout bounds a pass at ~25 s.
8. **Bitbucket has no PKCE (Finding 13).** The authorization-code flow for Bitbucket is the only provider-specific gap left in the OAuth hardening.
9. **Transport-error redaction lost its proof (Finding 8).** The code path is fixed (`Transport error`), but the fixture scenario was removed during this pass, so the behaviour is no longer asserted anywhere.

Operational notes:

- Rejecting the placeholder key also makes objects already encrypted with `your-secret-key` unreadable (500 on delivery). This is fail-closed and intentional, but it needs an upgrade note for any deployment that used the default `.env` value; `docs/release-notes.md:143` and `:160` already say not to copy that file.
- The tree did not build at snapshot time. None of the 16 build errors were in the files reviewed here, but **no fix in this document is proven until the bundle builds and the fixtures run**.

## Proof inventory and runtime status

| Proof file | Scenarios relevant to this review | Recorded pass? |
|---|---|---|
| `vcs-proof.mjs` | `installations_are_project_scoped`, `cross_project_installation_denied`, `vcs_project_membership_and_permissions_required`, `authorize_state_pkce_and_redirect_hardening`, `entire_token_requires_exp_iat_and_bounded_lifetime`, `receipt_claim_and_installation_write_are_atomic`, `provider_redirects_do_not_forward_tokens`, `webhook_body_size_enforced_before_buffering` | No run log committed |
| `storage-encryption-proof.mjs` / `.md` | `placeholder_key_rejected` plus 11 envelope scenarios | `docs/release-notes.md:59` records 12 scenarios verified |
| `s3-gateway-proof.mjs` | valid header-signed and presigned requests; bad signature; bad presigned signature; presigned expiry; `signed_header_rules` (`UNSIGNED-PAYLOAD`, `STREAMING-*`, empty hash, missing `host`, missing content hash, unsigned `x-amz-*`, added query) | No run log; `docs/release-notes.md:61` says runtime re-verification is still required |
| `avatars-proof.mjs` | private destinations; `allowRedirects:false`; redirect chain; browser redirect refusal; error detail; SVG CSP; `rate_limit`; `rate_limit_ignores_forwarded_for` | No run log committed |
| `webhooks-proof.mjs` | no drain on read; query redaction; `redirect_is_a_delivery_failure` | No run log committed; **transport-error scenario absent** |
| `migrations-api-proof.mjs` | `encrypted_import`; `encrypted_export_round_trip`; `import_size_bound`; `mapped_address_rejected`; `provider_destination_policy`; `provider_credentials_post_only` | No run log committed |
| `crates/fullboard/worker/src/s3/auth.rs` `#[cfg(test)]` | AWS header-signed vector `:526`, presigned vector `:549`, hex comparison `:564` | Unit tests exist; **not run** (no testable lib target, native test build fails) |

## Verification limits

- No bundle was produced and no fixture ran: `cargo +1.99.1 check --target wasm32-unknown-unknown -p fullboard-worker` failed on 16 errors, all in files outside this review's scope, while another session was mid-edit; `cargo test --lib` cannot run because the crate is `cdylib`-only. Every claim here is a source read.
- The native `cargo +1.99.1 check -p fullboard-worker --offline` (with `CARGO_TARGET_DIR=/tmp/opencode/security-target`) also fails, on a moving set of in-flight errors in other modules (`alerts`, `database_queries`, `messaging`, `mqtt`, `oidc_mock`, `project`, `vcs`); it reports **no** diagnostic in `outbound.rs` or `migrations/providers.rs`, and `rustfmt +1.99.1 --check` passes on both. Type-checking does run for those files: the first build reported their errors before they were fixed, and later builds reported none.
- The working tree moved during the pass (`HEAD` `ed07d68f11` → `2bef6fc8cd`; 13 → 50 dirty entries; several files re-read with different content). Worker line numbers were generated at 2026-11-25T01:05Z; fixtures are cited by scenario name because their line numbers changed twice during the pass. Re-anchor with the quoted code before merge.
- The browser service is outside this repository; Finding 4 cannot be closed from this tree alone.
- A static fix is not a verified fix. The VCS admin grant, S3 SigV4 comparison, placeholder-key rejection, provider-credential handling, the DNS policy and the remaining proof scenarios still need a disposable runtime run before merge sign-off.
- The DoH path in `outbound.rs` was reviewed statically only; no resolver request was made, and the Miniflare fixtures have no route for `cloudflare-dns.com`, so the pinned-address path is untested.

## Open items

| # | Status | Severity | Owner / file | Why it is open |
|---|--------|----------|--------------|----------------|
| 4 | Partially fixed | High (conditional) | `crates/fullboard/worker/src/avatars/generated.rs:770-979`; browser-service deployment | Subresource fetches and the browser's second DNS resolution are not validated; `allowRedirects:false` is advisory; one request costs up to six worker GETs |
| 10 | Partially fixed | Medium (conditional) | `crates/fullboard/worker/src/outbound.rs:96-217`; `webhooks/url.rs:44-84`; `avatars/generated.rs:1040-1055`; `migrations/providers.rs:259-302` | Only migrations resolves; the pinned URL is discarded and the connect path is disabled; webhooks and avatars do not resolve at all |
| 7 | Partially fixed | Low | `crates/fullboard/worker/src/vcs.rs:496-537` vs `project.rs:76-109` | Inline session predicate omits the project-team binding and the `teamInternalId` / `team.source_sequence` guard |
| 17 | Partially fixed | Low | `crates/fullboard/worker/src/avatars/generated.rs:111-223` | No concurrency cap or cache; requests without `cf-connecting-ip` share one quota bucket; quota starts after credential resolution |
| 6 | Residual | Low | `crates/fullboard/worker/src/migrations/transfer.rs:1545-1550`, `:1607-1621` | Plaintext export if the bucket says `encryption=true` but the key was removed after bucket creation |
| 9 | Residual | Low | `crates/fullboard/worker/src/vcs.rs:2024` | Receipt lock remains project-scoped rather than provider-scoped; receipt path has no proof scenario |
| 5 | Residual | Low | `crates/fullboard/worker/src/events.rs:82`; `webhooks/delivery.rs:38-41` | Delivery requires the Cron Trigger; a pass can overshoot the 10 s budget by one 15 s delivery (~25 s) |
| 13 | Residual | Low | `crates/fullboard/worker/src/vcs.rs:1447-1449` | Bitbucket authorization-code flow has no PKCE |
| 8 | Coverage gap | Low | `crates/fullboard/migration/fixtures/webhooks-proof.mjs` | The transport-error redaction scenario was removed; the behaviour is code-verified only |

## How to re-anchor before merge

The line numbers in this file were generated at 2026-11-25T01:05Z while another session was editing the tree. Re-run these greps against the commit you intend to merge; each returns the anchor quoted in the corresponding section:

```sh
grep -nF 'if access::admin_mode'        crates/fullboard/worker/src/vcs.rs
grep -nF 'value != "your-secret-key"'  crates/fullboard/worker/src/storage/files/encryption.rs
grep -nF 'let expected = hex_encode'    crates/fullboard/worker/src/s3/auth.rs
grep -nF 'let url = match screenshot_destination' crates/fullboard/worker/src/avatars/generated.rs
grep -nF 'crate::webhooks::drain'       crates/fullboard/worker/src/events.rs
grep -nF 'pub(crate) async fn drain'    crates/fullboard/worker/src/webhooks/delivery.rs
grep -nF 'let envelope ='               crates/fullboard/worker/src/migrations/transfer.rs
grep -nF 'fn printable_url'             crates/fullboard/worker/src/webhooks/delivery.rs
grep -nF 'async fn verify_receipt'      crates/fullboard/worker/src/vcs.rs
grep -nF 'pub(crate) async fn resolve_address' crates/fullboard/worker/src/outbound.rs
grep -nF 'const CREDENTIALS_HEADER'     crates/fullboard/worker/src/migrations/providers.rs
grep -nF 'Signed aws-chunked payloads are not supported' crates/fullboard/worker/src/s3.rs
grep -nF 'fn pkce_enabled'              crates/fullboard/worker/src/vcs.rs
grep -nF 'async fn read_limited_body'   crates/fullboard/worker/src/vcs.rs
grep -nF 'async fn throttle'            crates/fullboard/worker/src/avatars/generated.rs
grep -nF 'async fn read_object'         crates/fullboard/worker/src/migrations/transfer.rs
```