# Security Review — Newly Ported Worker Modules

- **Date:** 2026-11-24
- **Scope:** `crates/fullboard/worker/src/{webhooks.rs,webhooks/**,avatars/**,vcs.rs,s3/**,storage/files/encryption.rs,migrations/**,videos/**,reviews/**,access.rs,scopes.rs,permissions.rs}`
- **Method:** Static, read-only source review against the PHP reference behaviour and the existing platform helpers. No Rust or configuration files were changed. No tests, containers, network calls, or external services were run.
- **Status:** **Runtime verification pending.** Findings below are code-level. The S3 authentication defect and the VCS authorization bypass should be reproduced in a disposable test environment before merge.

Severity labels:

- **Critical** — cross-tenant read/write or equivalent platform compromise with a realistic attacker.
- **High** — confidentiality/integrity failure, or a security control that is provably not working.
- **Medium** — exploitable under stated preconditions, or a significant defense-in-depth gap.
- **Low** — hardening, information leak, or availability issue with limited impact.
- **Confirmed** — the defect is visible in the reviewed source.
- **Conditional** — impact depends on deployment/network configuration that cannot be established statically.
- **Hardening** — no direct exploit found, but the implementation is weaker than it should be.

---

## Executive summary

| # | Severity | Area | Finding | Status |
|---|----------|------|---------|--------|
| 1 | **Critical** | VCS | `mode=admin` accepts any console session and VCS never applies `project::GRANTED`, so any console account can read, delete, or operate another project's VCS installations and repositories | Confirmed |
| 2 | **High** | Storage encryption | The file-encryption master key accepts the shipped `your-secret-key` placeholder, unlike the JWT/auth-secret paths | Confirmed |
| 3 | **High** | S3 | SigV4 verification compares a 32-byte raw HMAC to the 64-character hex signature, so every valid signature is rejected | Confirmed |
| 4 | **High** (conditional) | Avatars | Screenshot generation delegates an attacker-supplied URL to the browser service, which follows redirects without worker-side destination checks | Confirmed code, deployment-dependent impact |
| 5 | **Medium** | Webhooks | Delivery is drained synchronously inside authenticated API requests (50 deliveries × 15 s) | Confirmed |
| 6 | **Medium** | Migrations | Export files are written to R2 as plaintext while both the bucket and the file model claim `encryption: true` | Confirmed |
| 7 | **Medium** | VCS | Session-mode VCS authorization checks membership roles but not the project `$permissions` read grant used by `project::GRANTED` | Confirmed |
| 8 | **Medium** | Webhooks | Failure logs keep URL query values and raw fetch error text, and the log is returned by the API | Confirmed |
| 9 | **Medium** | VCS | Provider API requests follow redirects with bearer tokens/client secrets; receipts accept missing `exp` | Confirmed |
| 10 | **Medium** | Outbound fetch | Webhook/avatar/migration destination checks are syntactic; DNS answers are not resolved and pinned | Conditional / hardening |

---

## Findings

### 1. Critical — VCS `mode=admin` bypasses project membership (cross-tenant read/write)

**Files:** `crates/fullboard/worker/src/vcs.rs:397-401`, `crates/fullboard/worker/src/vcs.rs:450-465`, `crates/fullboard/worker/src/vcs.rs:513-531`, `crates/fullboard/worker/src/vcs.rs:557-575`, `crates/fullboard/worker/src/access.rs:304-311`, `crates/fullboard/worker/src/project.rs:356-387`

`vcs::authorize` has this console-admin branch:

```rust
if access::admin_mode(request, &project)? {
    return match crate::project::console_proof(request, &db).await? {
        Ok((_, actor)) => Ok(Ok(Caller { project, actor })),
        Err(denial) => Ok(Err(denial.response()?)),
    };
}
```

`console_proof` proves only that the caller has a valid **console** session. It does not prove that the caller is a member of the target project. All VCS queries then use `caller.project`:

- `installation_row` selects `WHERE project_id = ?1 AND id = ?2` (`vcs.rs:513-519`)
- `get_installation` returns the model (`vcs.rs:557-563`)
- `delete_installation` deletes by `project_id` (`vcs.rs:565-575`)
- list, repository browsing, branch/content reads, repository creation, external deployment updates, and installation-token minting all use the same unverified project.

The reference `GRANTED` predicate (`crates/fullboard/worker/src/project.rs:39-69`) explicitly joins the console session to the target project's team membership and checks roles and project permissions. Migrations and reviews use it (`migrations.rs:149-169`, `reviews.rs:258-271`); VCS does not.

**Exploit path**

1. The attacker signs in to any Appwrite console account (every account can have a console session).
2. The attacker knows or guesses a victim project ID. Project IDs are frequently exposed in client configuration and URLs, and a removed member retains knowledge of the ID.
3. The attacker sends, for example:
   ```http
   GET /v1/vcs/installations?project=<victim>&mode=admin
   Cookie: a_session_console=<attacker console session>
   ```
   or uses `X-Appwrite-Mode: admin`.
4. `admin_mode` returns true; `console_proof` succeeds; `Caller { project: "<victim>", actor: "<attacker>" }` is returned.
5. The attacker can list/read/delete the victim's VCS installations, list repositories and namespaces, read repository contents, create provider repositories, and trigger external deployments. For GitHub App installations, `installation_token` mints a fresh installation token from the victim's installation ID (`vcs.rs:880-929`).
6. The attacker can also start `GET /v1/vcs/github/authorize?project=<victim>&mode=admin` and bind their own GitHub installation to the victim project, because `authorize_redirect` signs a state containing the unverified project (`vcs.rs:1261-1275`).

**Impact:** Cross-tenant disclosure of VCS organization/installation metadata and repository contents, cross-tenant state change (delete installations, create repositories, alter deployments), and use of the victim's provider credentials.

**Fix**

- Do not accept `console_proof` alone for a project-scoped action. Call `project::GRANTED` with the proof and the required scope (`vcs.read`/`vcs.write`) exactly like `migrations::Grant::authenticate` and `reviews::admin`, or reuse a shared `authorize_named`.
- Re-check project existence, `rest_enabled`, service enablement, and membership in the same query/auth boundary that later reads the project data.
- Add E2E tests for a console user who is not a member of the target project: every VCS route must return 404/401, not the project's data.

---

### 2. High — storage encryption accepts the shipped placeholder key

**File:** `crates/fullboard/worker/src/storage/files/encryption.rs:95-101`

```rust
fn master_key_for(env: &Env, version: &str) -> Option<Vec<u8>> {
    let secret = env
        .var(&format!("_APP_OPENSSL_KEY_V{version}"))
        .ok()
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty())?;
    Some(Sha256::digest(secret.as_bytes()).to_vec())
}
```

The sibling secret paths reject the shipped value:

- `crates/fullboard/worker/src/auth_secrets.rs:32-36` filters `!key.is_empty() && key != "your-secret-key"`
- `crates/fullboard/worker/src/jwt.rs:14-18` and `:34-38` filter the same placeholder
- `crates/fullboard/worker/src/vcs.rs:1200-1203` filters it for state signing

Storage encryption alone accepts it. The repository's default `.env` contains `_APP_OPENSSL_KEY_V1=your-secret-key` (line 4). A deployment that keeps the default and enables bucket encryption therefore derives a publicly known AES-256 master key.

**Exploit path:** Anyone who obtains an encrypted R2 object or backup (provider support, misconfigured bucket, leaked object key, or another application with R2 access) can unwrap the per-file key with the public placeholder.

**Impact:** This defeats the encryption-at-rest guarantee without needing the instance secret. It is not an API-level cross-tenant read by itself, hence High rather than Critical.

**Fix:** Reject empty values **and** the placeholder in `master_key_for`, exactly as `auth_secrets::instance_key` does. Fail closed with the existing `encryption_key_missing` response. Add a unit test that `master_key` returns `None` for `your-secret-key`. Consider also enforcing a minimum key length/entropy at startup.

---

### 3. High — S3 SigV4 verification rejects every valid signature

**File:** `crates/fullboard/worker/src/s3/auth.rs:163-164`, `:420-424`, `:433-438`

```rust
let expected = hmac_sha256(signing_key.as_slice(), string_to_sign.as_bytes());
if !constant_time_eq(expected.as_slice(), signature.as_bytes()) {
    continue;
}
```

`hmac_sha256` returns the raw 32-byte HMAC (`finalize().into_bytes().to_vec()`). `signature` comes from `Authorization: ... Signature=<hex>` or `X-Amz-Signature=<hex>` and is a 64-character **hex string**. `constant_time_eq` returns `false` immediately when the lengths differ, so the comparison never succeeds for a legitimate SigV4 client. `is_sha256_hex` at `:440-442` confirms the presigned form is expected to be 64 hex characters.

**Exploit path:** There is no authentication bypass: an attacker still cannot produce a matching digest. The observable path is that every legitimate S3 client, including the storage SDK and presigned-URL flows, receives `403 SignatureDoesNotMatch`, so the S3 surface cannot be used or security-tested.

**Impact:** The S3 gateway is unusable: every valid request gets `403 SignatureDoesNotMatch`. This is a confirmed correctness/availability defect in a security control, not an authentication bypass. Because there are no SigV4 tests in the tree, this also means the surrounding auth logic has not been exercised.

**Fix:** Either compare decoded bytes:

```rust
let signature = hex::decode(signature).map_err(...)?; // reject non-hex / wrong length
if !constant_time_eq(&expected, &signature) { ... }
```

or hex-encode `expected` and compare lowercase hex. Add an AWS-published SigV4 test vector (header-signed and presigned) and a negative test. Do not run a live S3 request as part of this review.

---

### 4. High (conditional) — screenshot endpoint can be used as an internal-network SSRF pivot

**Files:** `crates/fullboard/worker/src/avatars/generated.rs:592-650`, `:682-695`, `:787-802`, `:841-877`

`image` and `favicon` fetch directly from the worker and correctly use `RequestRedirect::Manual` with `public_url` re-validation on every hop (`generated.rs:841-877`). The screenshot path does not:

- It validates only the initial URL with `public_url` (`:595`).
- It forwards that URL to `_APP_BROWSER_HOST` (`:650`, `:682-689`).
- The request to the browser service uses `RequestRedirect::Follow` (`:687`).
- The browser service renders the page and follows its own redirects/subresources. The worker has no visibility into the final destination.

**Exploit path (conditional on the browser service's network reachability):**

1. An unauthenticated caller requests:
   `GET /v1/avatars/screenshot?url=https://attacker.example/redirect`
2. The attacker's endpoint returns `302 Location: http://169.254.169.254/latest/meta-data/` (or `http://<internal-service>:<port>/`, `http://redis:6379/`, etc.).
3. The browser service follows the redirect with its own network position and renders the internal response.
4. The worker returns the rendered screenshot to the caller, disclosing internal page content; GET-only internal state changes are also possible.

The same class of issue exists for any internal endpoint reachable from the browser service. The comment at `:638-640` says the browser service “owns the destination policy”; that policy is not enforced in this repository and must be treated as an external trust boundary.

**Impact:** Internal-service response disclosure through screenshots, GET-based internal state changes, and access to cloud metadata or control-plane endpoints reachable from the browser service's network position.

**Fix:** Have the browser service enforce a destination allowlist/private-IP block on every request and redirect, or replace this proxy with a service that validates each hop. At minimum, block private/link-local/metadata ranges, disable redirects unless re-validated, and rate-limit the public screenshot route. Document the browser service's egress policy as a deployment requirement.

---

### 5. Medium — webhook delivery runs synchronously inside API requests

**Files:** `crates/fullboard/worker/src/webhooks.rs:222-227`, `crates/fullboard/worker/src/webhooks/delivery.rs:165-214`, `:37-38`, `:348-352`

Every authenticated `/v1/webhooks` request drains due deliveries before dispatching the route:

```rust
if let Err(error) = drain(env, Some(&project)).await { ... }
```

`drain` claims up to 50 rows (`delivery.rs:181`) and processes them **sequentially**. Each delivery can spend `TIMEOUT_MS = 15_000` on a fetch (`:37`, `:350`). A single list/get/create request can therefore be held for up to 50 × 15 s, far beyond normal Worker request/CPU/wall limits, and a slow or malicious webhook can make the API call time out. The request path is also a safe-method (`GET`) side effect: a logged-in console user or a project key with `webhooks.read` can trigger outbound calls.

The module comment acknowledges this is an interim hook. There is also no retention/pruning for `pending` rows when no request arrives (`prune` only removes delivered/failed/skipped rows), so payloads can accumulate.

**Exploit path:** A holder of a `webhooks.read` key (or a console session) repeatedly calls `GET /v1/webhooks` while 50 deliveries are due; each call blocks on up to 50 × 15 s of outbound fetches, and a webhook target that stalls can hold the API request open until the Worker timeout.

**Impact:** Availability/DoS of the webhooks API, request latency, duplicate work after lease expiry, and unbounded retention of event payloads.

**Fix:** Remove `drain` from the request path. Invoke it from the scheduler/queue consumer (the one-line hook already documented in `delivery.rs:13-15`), process a small bounded batch per invocation with a per-delivery timeout budget, and add a retention job for pending rows. If a request-triggered drain must remain as a fallback, only claim one batch with a total time budget and never block the response.

---

### 6. Medium — migration exports claim encryption but are stored as plaintext

**Files:** `crates/fullboard/worker/src/migrations/transfer.rs:1351-1389`, `:1412-1430`; `crates/fullboard/worker/src/storage/files/encryption.rs:132-146`; `crates/fullboard/worker/src/storage/files/delivery.rs:49-57`

`create_export_file` writes the CSV/JSON bytes directly:

```rust
env.bucket("FILES")?.put(&key, bytes.to_vec())...
```

The stored file model then claims `"encryption": true` (`transfer.rs:1388`), and the default bucket created by `ensure_default_bucket` also declares `"encryption": true` (`transfer.rs:1424`). No file key is created, no envelope is stored in R2 custom metadata, and `sizeActual` is the plaintext length. Storage delivery trusts the object's R2 metadata, not the model (`delivery.rs:49-57`), so it serves the bytes as plaintext. The data is therefore unencrypted at rest despite the bucket/file flag.

The same inconsistency affects imports: `import` reads the object directly (`transfer.rs:589`) without opening an envelope, so an encrypted file uploaded through the normal storage path cannot be parsed as a migration import.

**Exploit path:** A caller with `migrations.read` exports a collection; the export is written to the project's default bucket as plaintext. Anyone who can read the underlying R2 object/backup, or who obtains the project key/file access later, reads the collection without decrypting it, despite the bucket and model claiming encryption.

**Impact:** Confidentiality-at-rest failure for exported collections (which can contain all project data), and a functional import failure for encrypted uploads. R2's own at-rest encryption may reduce the practical exposure, but the platform's advertised bucket policy is not applied.

**Fix:** Route exports through the normal storage upload preparation (create envelope, compress if configured, write custom metadata, record `sizeActual`), or set `encryption: false` and document the exception if exports must remain plaintext. For imports, detect the envelope from R2 metadata and decrypt before parsing.

---

### 7. Medium — VCS session authorization skips project `$permissions`

**File:** `crates/fullboard/worker/src/vcs.rs:450-465`

The session branch accepts a project member when their team role is `owner`, `admin`, `developer`, or the project-prefixed equivalents:

```sql
SELECT 1 FROM platform_memberships m, json_each(m.roles) r
WHERE m.project_id = ?1 AND m.user_id = ?2 AND m.confirmed = 1
  AND r.value IN ('owner','admin','developer', ...)
```

It does not consult the target project's `$permissions`, while `project::GRANTED` (`project.rs:61-68`) requires the matching `read("team:<teamId>/<role>")` grant. A project whose metadata restricts a role (for example a developer role without the project read grant) still permits VCS installation listing, repository reads, and writes through this path. The console-admin branch has the stronger issue in Finding 1, but the session branch has the same omission at lower impact.

**Exploit path:** A user who remains a confirmed `developer` in the team but whose role is removed from the project metadata `$permissions` calls `/v1/vcs/...?project=<project>` with their project session cookie; the role check passes even though other project APIs using `GRANTED` deny the same user.

**Impact:** A member whose role is present but whose project permissions deny access can still use VCS endpoints within that project; this is an intra-tenant authorization bypass, not cross-tenant.

**Fix:** Use `project::GRANTED` for both console and session modes, passing `vcs.read`/`vcs.write`, and reuse the same predicate in the key branch for consistency.

---

### 8. Medium — webhook logs retain URL query values and raw fetch errors

**Files:** `crates/fullboard/worker/src/webhooks/delivery.rs:101-109`, `:139-156`, `:444`

`printable_url` strips only URL username/password:

```rust
url.set_username("");
url.set_password(None);
```

Query-string credentials (for example `https://example/hook?token=...`) remain in the stored log. `failure_log` also stores `error.to_string()` for transport failures (`:151-153`), which may include the destination URL or other internal detail. The log is returned by `GET /v1/webhooks` and `/v1/webhooks/{id}` to any caller with `webhooks.read` (`webhooks.rs:67-84`, `:571`).

**Exploit path:** A project administrator configures a webhook with a query-string token; a project viewer/key holder with only `webhooks.read` lists the webhook and reads the token, or triggers a transport failure whose error text contains the URL. The leaked token can then be used against the receiver.

**Impact:** A webhook URL token or a transport error containing sensitive endpoint data is exposed to project readers (and potentially to audit/UI surfaces) even though the signing secret and basic-auth password are masked.

**Fix:** Remove the entire userinfo and query from the logged URL (or replace values with `***`), and replace transport error text with a fixed, categorized message. Never log the raw `worker::Error`/fetch error in a field returned by the API.

---

### 9. Medium — VCS provider HTTP requests follow redirects with bearer tokens

**Files:** `crates/fullboard/worker/src/vcs.rs:958-961`, `:971-982`, `:942-965`

`send()` creates a `RequestInit` without setting `RequestRedirect`, so provider API requests use the default `Follow`. Provider requests carry `Authorization: Bearer <installation/OAuth token>` (`vcs.rs:971-982`). A provider endpoint (particularly a self-hosted Gitea/GitLab endpoint or a compromised/malicious provider) that redirects can cause the token to be sent to the redirect target, depending on the runtime's redirect credential handling. The same client is used for OAuth token exchange, where the request body also contains the client secret.

**Exploit path:** A self-hosted provider endpoint under attacker control, or a compromised provider, returns a redirect to an attacker host. The worker follows it with the installation/OAuth bearer token (and, for token exchange, the client credentials) and the attacker captures them.

**Impact:** Theft of a provider installation/OAuth token or OAuth client secret, permitting repository access or token minting outside the platform. Conditional on control/compromise of the configured provider endpoint, but the redirect policy should not rely on provider goodwill.

**Fix:** Set `RequestRedirect::Error` (or manual with explicit same-origin validation) on all provider API and token-exchange requests. Add a test that a provider redirect is not followed. Also require `exp`/`iat` on all provider JWTs and receipts; see the receipt note below.

**Related low-severity note:** `verify_receipt` accepts a receipt without `exp` (`vcs.rs:2170-2179`) and binds the one-time lock to `state.project_id`, so a captured receipt without an expiry can be replayed once in each project. The Entire event JWT itself correctly rejects a missing `exp` (`vcs.rs:4133`). Require `exp` on receipts and bind the receipt lock to the provider and project.

---

### 10. Medium / conditional — outbound destination checks are not DNS-pinned

**Files:** `crates/fullboard/worker/src/webhooks/url.rs:44-76`, `crates/fullboard/worker/src/webhooks/delivery.rs:259-273`, `crates/fullboard/worker/src/avatars/generated.rs:787-802`, `:841-853`, `crates/fullboard/worker/src/migrations/providers.rs:333-359`

Webhook and avatar URLs are validated by hostname syntax/public-suffix checks. They do not resolve DNS and do not pin the resolved address. A hostname that resolves to `127.0.0.1`, `169.254.169.254`, a Docker service name, or an RFC1918 address at connect time will pass validation if the initial labels look public. `avatars/generated.rs:785-786` explicitly acknowledges that the Workers runtime does not let the worker pin the DNS answer.

**Exploit path:** An attacker registers or controls a public hostname whose DNS answer is a private/metadata address at the moment the worker fetches it, then submits it as an avatar URL (public) or a webhook URL (project admin). The syntactic check passes; the actual connection goes wherever DNS points.

**Impact:** SSRF to internal services or cloud metadata if the Worker runtime/browser service allows such egress. Cloudflare Workers generally block private-IP fetch destinations, so this is **conditional** there; self-hosted/Workers-for-Platforms or proxied runtimes may differ. The webhook path is authenticated and project-admin controlled; the avatar image/favicon paths are public and therefore the more attractive target. The screenshot path is already covered separately in Finding 4.

**Fix:** Resolve the hostname with a trusted resolver, reject any private/link-local/loopback/metadata answer, and connect to the validated IP where the runtime supports it. Reject known wildcard-DNS services and document the egress policy. At minimum, add an explicit deny list for metadata addresses and private ranges and add a runtime integration test.

---

### 11. Low / hardening — S3 accepts unsigned payloads and does not require `host` in signed headers

**File:** `crates/fullboard/worker/src/s3/auth.rs:127-136`, `:240-248`

`verify_signed_amz_headers` excludes `x-amz-content-sha256`, and `verify_payload` accepts empty, `unsigned-payload`, and any `streaming-*` value. For header-signed requests this means a captured request marked `UNSIGNED-PAYLOAD` can have its body changed without invalidating the signature (TLS is the only remaining integrity control). The presigned form is expected to use `UNSIGNED-PAYLOAD`, but the header-signed form should not silently accept it.

`host` is required to be signed only for presigned requests. A header-signed request can omit `host`, so the signature does not bind the authority.

**Exploit path:** An attacker who can intercept or replay a header-signed request that declares `UNSIGNED-PAYLOAD` can substitute the body within the 15-minute clock window. A request signed for one authority can be replayed against another host that accepts the same signature because `host` is not required in `SignedHeaders`.

**Impact:** Body/authority tampering and replay against an intermediate proxy or a multi-host deployment; no cross-tenant object access by itself because the credential project is still bound.

**Fix:** Require `host` and `x-amz-content-sha256` in `SignedHeaders` for header authentication; reject `UNSIGNED-PAYLOAD` and unsupported `STREAMING-*` forms, or implement keyed chunk-signature verification. Keep presigned behavior as intended.

---

### 12. Low — migrations IPv4-mapped IPv6 host bypass

**Files:** `crates/fullboard/worker/src/migrations/providers.rs:343-359`, `:362-381`

`public_host` parses bare IP strings, but an IPv6 URL host is bracketed (`[::ffff:127.0.0.1]`). `parse::<IpAddr>()` fails on the brackets, then the fallback label check accepts the value because it contains dots and the labels do not start/end with `-`. The V6 branch of `public_address` also does not reject IPv4-mapped addresses. Provider network access is currently disabled (`providers::fail_job` and the report endpoint state that outbound access is unavailable), so this is dormant, but it becomes an SSRF bypass if provider imports are enabled.

**Exploit path:** Once provider imports are enabled, submit `http://[::ffff:127.0.0.1]/` or `http://[::ffff:169.254.169.254]/` as the Appwrite/Supabase endpoint or database host; the validator accepts it and the provider client connects to loopback/link-local.

**Impact:** Internal SSRF to localhost, cloud metadata, or service ports from the migration worker; dormant while provider outbound is disabled.

**Fix:** Strip `[`/`]`, parse the result as `IpAddr`, and reject `to_ipv4_mapped()` private/loopback/link-local addresses. Reject any host containing `:` after bracket removal. Add the same `private_v6` logic already used by `avatars/generated.rs:820-828`.

---

### 13. Low — VCS OAuth redirect/state hardening gaps

**Files:** `crates/fullboard/worker/src/vcs.rs:1253-1259`, `:1273-1275`, `:1108-1118`, `:1286-1325`

- `success` and `failure` are caller-supplied and become `Location` targets without an `http(s)`/host allowlist. An authorized project developer can create an open redirect (`?success=https://evil.example`) for phishing.
- The signed state contains project, user, expiry, nonce, and URLs, but not the provider. A state minted for one provider can be presented to another provider's callback (the same user/project is still required, so this is not a CSRF bypass).
- The GitLab/Gitea/Bitbucket authorization-code flow does not use PKCE. These are confidential-server flows with a client secret, but PKCE is still recommended to harden code interception.

**Exploit path:** A project developer shares a `/v1/vcs/.../authorize?success=https://evil.example` link; after the victim completes the provider flow, the platform redirects to the attacker-controlled URL. A stolen authorization code from a compromised redirect URI is also easier to redeem without PKCE.

**Impact:** Open redirect/phishing, weaker OAuth code-interception resistance. No direct cross-tenant access because the callback still requires the initiating user's console session and a signed state.

**Fix:** Validate success/failure URLs with `http::registered_redirect` or an explicit allowlist; add a provider field to the signed state and verify it; add PKCE for providers that support it.

**Note:** `authorize_redirect` state creation is itself reachable through the cross-tenant issue in Finding 1; fixing Finding 1 also limits who can create states for a project.

---

### 14. Low — VCS webhook body is buffered before the size limit

**File:** `crates/fullboard/worker/src/vcs.rs:4009-4012`

`request.bytes().await?` reads and buffers the entire body before checking `MAX_WEBHOOK_BYTES`. The VCS event endpoints are public (signature-gated) and can be called without a valid signature. A large body can consume Worker memory/CPU before the 413 is returned. Check `Content-Length` first and stream with an early cutoff where possible.

**Exploit path:** Send an unsigned POST with a multi-megabyte (or larger) body to `/v1/vcs/github/events`; the body is fully buffered before signature rejection.

**Impact:** Unauthenticated memory/CPU exhaustion and request-latency amplification on a public endpoint.

**Fix:** Check `Content-Length` before reading, then stream with a hard cap and reject early; keep the signature check before any expensive parsing.

---

### 15. Low — webhook 3xx responses are marked delivered

**File:** `crates/fullboard/worker/src/webhooks/delivery.rs:353-375`

`RequestRedirect::Manual` prevents the payload from being forwarded, but any status below 400 (including 301/302/307/308) falls through to `Outcome::Delivered`. A webhook that redirects is reported as successfully delivered even though the body was not sent to the final destination.

**Exploit path:** A webhook endpoint that returns `302` (misconfigured, expired certificate flow, or a decommissioned host) is recorded as delivered, so the project believes events arrive while no payload reached the receiver.

**Impact:** Silent event loss and suppressed retries; delivery status is misleading to project operators.

**Fix:** Treat 3xx as a delivery failure (or implement an explicit, validated redirect policy) and surface the status in `logs`.

---

### 16. Low — avatar SVG responses lack a restrictive CSP

**File:** `crates/fullboard/worker/src/avatars/generated.rs:370-375`, `:906-913`

The SVG sanitizer is an allowlist and appears sound on review (no `script`, `style`, event attributes, `href`/`xlink:href`, `foreignObject`, or external `url(...)`). However, sanitized SVGs are served inline with only `X-Content-Type-Options: nosniff`; a future sanitizer regression would execute on the platform origin.

**Exploit path:** A parser differential or a newly allowed SVG element/attribute in a future change could turn a attacker-supplied favicon into script execution when a victim opens the avatar URL directly.

**Impact:** Same-origin script execution in the platform's avatar origin if the sanitizer is weakened; currently only defense-in-depth.

**Fix:** Add `Content-Security-Policy: default-src 'none'; sandbox` (or serve as `Content-Disposition: attachment`) for SVG responses as defense in depth. The same recommendation applies to any other inline SVG surface.

---

### 17. Low — public avatar fetches have no rate limit and a 10 MB decode budget

**File:** `crates/fullboard/worker/src/avatars/generated.rs:33-38`, `:841-895`

`/v1/avatars/image`, `/favicon`, and `/screenshot` are public, accept arbitrary public URLs, follow up to five redirects, fetch up to 10 MB, and then decode/transform the image. There is no rate limit or per-tenant quota in this module.

**Exploit path:** An attacker scripts repeated requests with large or expensive images and redirects, using the deployment as an open image proxy and consuming CPU/memory.

**Impact:** Resource exhaustion and abuse of the platform's egress IP reputation; no data access by itself.

**Fix:** Add a platform rate-limit/abuse control, cap concurrent decode work, and consider caching/allowlisting known providers. The reference has the same feature, but the port should enforce a quota.

---

### 18. Low — migration provider credentials in GET query strings

**Files:** `crates/fullboard/worker/src/migrations/providers.rs:220-290`

The provider report endpoints take `key`, `serviceAccount`, `password`, etc. from the query string. This mirrors the reference GET API, but query strings are routinely captured by proxies, access logs, and browser history.

**Exploit path:** A credential present in a report URL is recorded by an upstream proxy, CDN access log, or browser history and later read by someone with access to those logs.

**Impact:** Disclosure of source-provider credentials (Appwrite API key, Supabase password, Firebase service account) beyond the intended request.

**Fix:** If these routes are ever enabled, prefer POST bodies or one-time tokens and redact query values from logs.

---

### 19. Low — screenshot errors return internal detail

**File:** `crates/fullboard/worker/src/avatars/generated.rs:693-695`, `:730-732`

`screenshot_failed(&error.to_string())` returns the browser-service/fetch error text to the caller. It is not a stack trace, but it can disclose internal hostnames, DNS failures, or service configuration.

**Exploit path:** Call `/v1/avatars/screenshot` with an unreachable/blocked URL and read the returned error text; repeat to probe whether internal names resolve or which service answered.

**Impact:** Internal configuration/network reconnaissance; low confidentiality impact.

**Fix:** Return a fixed `avatar_remote_url_failed` message and log the detail server-side.

---

### 20. Low — migration import reads the whole object before the 20 MB limit

**File:** `crates/fullboard/worker/src/migrations/transfer.rs:589-591`, `:721-736`

`read_object` buffers the full R2 object, then `import` checks `IMPORT_LIMIT`. A file larger than 20 MB (up to the storage bucket limit) is fully materialized before rejection.

**Exploit path:** A caller with `migrations.write` uploads a near-bucket-limit JSON/CSV file and starts an import; the Worker allocates the entire object before rejecting it.

**Impact:** Memory exhaustion / failed migration and Worker instability; authenticated and project-scoped.

**Fix:** Check `object.size()`/`Content-Length` first and stream with a cap.

---

## Secret handling audit

| Area | Reference masks? | Port behaviour | Result |
|------|------------------|----------------|--------|
| Webhook signing secret | Returned only on create/rotate | `Row::model` always emits `"secret": ""` for list/get/update; create and rotate return the clear value (`webhooks.rs:67-84`, `:555`, `:767`); stored sealed with `auth_secrets` | Pass (with log issue #8) |
| Webhook basic-auth password | Always empty in responses | `"authPassword": ""` everywhere; stored sealed; opened only for delivery (`webhooks.rs:78`, `:500`; `delivery.rs:308-325`) | Pass |
| VCS installation/OAuth tokens | Not in model | `installation_model` omits both tokens (`vcs.rs:496-511`); `upsert_installation` seals them; `Installation` is not serialized | Pass |
| Project API key secrets | Only to authorized reveal paths | Sealed secret opened only when `list_source`/`get` reveal is allowed (`project/keys.rs:126-145`, `:180-203`); digest lookup for authentication | Pass |
| Migration provider credentials | Reference stores them outside the response model | Port does not persist provider credentials at all; `providers.rs:127-211` stores only non-secret options | Pass (provider reports are disabled) |
| Storage file keys | Never in API model | Per-file key wrapped and stored in R2 custom metadata; model has no key field; `Envelope` never serialized | Pass (placeholder finding #2) |
| S3 credentials | Never returned | Project key digest lookup; no secret echoed; error bodies generic | Pass (broken verifier finding #3) |
| JWT/session secrets | Never returned | HS256 verification, session digest lookup; errors are generic | Pass |
| Webhook logs | Reference logs URL/body | Port logs sanitized userinfo but **not query values** and raw transport error text | **Fail — finding #8** |
| Migration errors | Reference strips `trace` | `error_entry` emits `"trace": null`; errors are returned as project data | Pass, but error strings may contain internal details (#19-adjacent) |
| Avatar/screenshot errors | Reference generic | Worker fetch errors can be returned to the caller | **Partial — #19** |

---

## Cross-tenant isolation audit

- **Webhooks:** project ID from `request_project`; every read/write and delivery lookup is `WHERE project_id = ?`; `project::GRANTED` validates key/membership. No cross-tenant path found. Delivery fan-out is project-scoped via the outbox trigger (`migrations/0106_webhooks.sql:65-79`).
- **Avatars:** photo metadata and team lookups are project-scoped; generated avatars are tenantless by design. The shared R2 key namespace (`_photos/{userId}`, `_photos_teams/{teamId}`) is not project-prefixed; a collision would require the same user/team ID and the same random photo ID, and `custom()` verifies the recorded size. This is a low-risk namespace observation, not a confirmed cross-tenant read.
- **VCS:** **fail** — Finding 1 (console admin project not verified) and Finding 7 (session project permissions not checked).
- **S3:** bucket and object queries include `project_id`; `selected_project` is bound to the credential project; copy sources are read through the same project scope. No cross-project object access found beyond the broken verifier.
- **Storage encryption / files:** object keys are random; DB rows and R2 object keys are project-scoped. Envelope AAD binds segment order but not project/object identity; copying ciphertext plus metadata into another object requires R2 and DB write access. Hardening, not a remote cross-tenant path.
- **Migrations:** database/collection/bucket/file lookups use `grant.project`; `internalFile` resigns console/default files to the caller's actor; `GRANTED` validates console membership; keys need the data scopes. No cross-tenant path found.
- **Videos:** all SQL uses `actor.project`; artifact keys are prefixed `videos/{project}/` and `artifact_key` rejects a path naming another project or `..`; document ACLs are checked with `data::video`/`video_or_not_found`. No cross-tenant path found.
- **Reviews/reports:** admin routes use `GRANTED`; service routes require `_APP_REVIEWS_SECRET`; all report/repository/review SQL is project-scoped. No cross-tenant path found.
- **Access/scopes/permissions:** key lookup is project-scoped; JWT binding rejects a different project; legacy JWTs require a session-owner row; role parsing is allowlisted. No direct escalation found beyond the VCS omissions above.

---

## Error-response audit

- All public handlers in scope return structured JSON or S3 XML through `http::error`/`xml::error`; no handler formats a backtrace, `Debug` error, or stack trace into a response.
- `migrations` strips the reference `trace` field (`transfer.rs:351-359`).
- S3 errors are generic (`s3.rs:132-146`, `:1688-1695`); worker errors are logged, not returned.
- VCS provider failures are reduced to status/transport/invalid messages (`vcs.rs:1002-1012`); no token or response body is echoed.
- Storage decryption failures are generic 500s (`storage/files/delivery.rs:208-210`).
- **Exceptions:** the screenshot endpoint returns fetch/browser-service error text (`avatars/generated.rs:693-695`, `:730-732`); migration error strings can carry internal operation detail; webhook logs are API-visible rather than an error response but contain raw transport text.
- Uncaught `worker::Error` values become a runtime 500. Cloudflare production normally renders a generic response; local `wrangler dev` may show more, so do not treat development output as the production contract. Add a top-level error mapping test if the deployment target differs.

---

## Verification notes / residual risk

- **Runtime is pending.** No `cargo test`, deployment, HTTP request, S3 client, OAuth flow, or external provider was exercised. The S3 verifier and the VCS cross-tenant path are the two items that most need a disposable-environment reproduction.
- **Reference comparison is behavioural.** The PHP reference was read for the webhook signing algorithm, masking rules, `GRANTED` predicate, and provider flows; no reference runtime was executed.
- **Deployment assumptions matter** for the screenshot/browser SSRF, DNS rebinding, Cloudflare private-IP blocking, and the `_APP_BROWSER_HOST` network position. These should be validated against the actual Wrangler/runtime egress policy.
- **Not deeply reviewed:** the outbox fan-out trigger in `migrations/0106_webhooks.sql` beyond its project scoping, SQL provider transfers (database import), the browser service itself, CORS/session cookie policy, realtime, and functions/sites consumers of VCS jobs. No destructive tests or external calls were made.

---

## Prioritized top 10

1. **Fix VCS `mode=admin` authorization (Finding 1).** Use `project::GRANTED`/`authorize_named` with the console proof and the required VCS scope; add a foreign-console-user E2E test. This is the only confirmed cross-tenant compromise found.
2. **Reject the placeholder encryption key (Finding 2).** Align `master_key_for` with `auth_secrets::instance_key`; fail closed and test the shipped default.
3. **Fix SigV4 signature comparison (Finding 3).** Decode the hex signature or hex-encode the HMAC; add AWS test vectors. Until fixed, the S3 gateway is unusable and its auth path is unverified.
4. **Do not delegate unvalidated redirects to the browser service (Finding 4).** Enforce private-IP/redirect policy in the browser service or proxy, and rate-limit the public screenshot route.
5. **Remove synchronous webhook drain from the API request path (Finding 5).** Use the scheduler/queue hook, bound batch and time, and prune pending rows.
6. **Apply the storage encryption envelope to migration exports (Finding 6).** Or mark them unencrypted and document; ensure imports decrypt.
7. **Use `project::GRANTED` for VCS session authorization (Finding 7).** Enforces project `$permissions`, not just team role names.
8. **Redact webhook URL query values and transport errors (Finding 8).** Keep only origin/path and a fixed error category in logs.
9. **Disable redirects on provider calls and require receipt expiry (Finding 9).** Use `RequestRedirect::Error`; require `exp` on receipts and bind the receipt lock to provider/project.
10. **Harden outbound destination resolution (Finding 10) and the S3 signed-header rules (Finding 11).** Resolve/pin public addresses, block metadata/private ranges, reject `UNSIGNED-PAYLOAD`/missing `host` for header-authenticated S3 requests.

Lower-priority follow-ups: migration IPv4-mapped host parsing (#12), VCS OAuth redirect/state/PKCE (#13), VCS webhook body buffering (#14), webhook 3xx handling (#15), SVG CSP (#16), avatar rate limits (#17), provider query credentials (#18), screenshot error detail (#19), import read limit (#20).

---

## No issue found (reviewed areas)

- **Webhook HMAC construction/verification:** manual HMAC-SHA1 over `url + payload`, including the >64-byte key-hash branch, matches the reference (`delivery.rs:112-129`; test vector at `:515-520`). Secret generation uses 64 random bytes (`webhooks.rs:367-371`); secrets/passwords are sealed; delivery IDs are stable per outbox/webhook pair; failures retain an attempt counter and backoff; delivery rows are project-scoped.
- **Webhook secret masking:** secret is empty in list/get/update models and returned only on create/rotate, matching the reference; basic-auth password is never returned.
- **Avatar redirect and size handling for image/favicon:** manual redirects with `public_url` re-validation on every hop (`generated.rs:841-863`), 10 MB body cap, private IPv4/IPv6 (including IPv4-mapped), no userinfo, private cache-control, MIME re-encoding, and path handling. The SVG allowlist strips scripts/styles/event handlers/`href`/external `url(...)`; no bypass found on static review. (CSP hardening remains in #16.)
- **VCS webhook signature verification:** GitHub `sha256=` HMAC, GitLab token, Gitea HMAC, Bitbucket `sha256=` HMAC, Origin Ed25519 with timestamp window/JWKS, Entire EdDSA with issuer/audience checks; comparisons use constant-time helpers. State is HMAC-signed, user-bound, expiring, nonce-locked, and one-time claimed (`vcs.rs:1142-1167`, `:1660-1676`).
- **VCS token storage/masking:** installation access/refresh tokens are sealed with project/installation AAD and never included in `installation_model`; installation/repository SQL is project-scoped once the caller's project is trusted.
- **S3 bucket/key mapping and path handling:** bucket and object queries include `project_id`; `object_path` rejects empty/dot/dot-dot folder segments; logical object keys are never used as R2 paths (R2 keys are random mutation tokens); presigned expiry is capped at 7 days with a 15-minute skew; the comparison helper is constant-time when the inputs are the same shape.
- **Storage encryption primitives:** 32-byte random per-file keys, random 96-bit nonces per segment, AES-256-GCM, AAD binds format version/segment index/final flag, segment reordering/truncation is rejected, wrapped keys use a separate AAD, envelope metadata is per object and survives bucket policy changes, and compression-before-encryption is reversed on read. Range decryption reads only the covered segments and verifies tags. The issues found are the key placeholder (#2) and export path (#6), not the primitive construction.
- **Migrations upload/authorization/path handling:** JSON/CSV only (no archive extraction), `internalFile` console/default access requires the caller's actor, project files are resolved by `project_id` and `bucket_id`, import requires the data write scope, export requires data read, CSV formula injection is escaped, row payloads are capped at 2 MB, and export filenames are sanitized. (Encryption gap is #6; read limit is #20.)
- **Videos:** session/key/guest scope split, document `$permissions` checks for reads/writes/deletes, guest-only `videos.play`, artifact keys prefixed by `videos/{project}/`, project-scoped SQL, and range caps. No cross-tenant path or ACL bypass found.
- **Reviews/reports:** admin routes use `GRANTED`; service routes require a non-empty `_APP_REVIEWS_SECRET` compared in constant time; repository/review/report/insight SQL is project-scoped; repository tokens are not minted or returned in this deployment.
- **Access/scopes/permissions:** scope names are allowlisted; project keys are digest-looked up and expiry-checked; API keys cannot claim `account`/`targets`; JWT verification requires HS256, no `kid`, validates `exp`/`iat`/`nbf` and caps lifetime; legacy JWTs require the session-owner table; role parsing rejects unknown actions/roles. No direct scope escalation was found outside the VCS authorization omissions.
- **Error bodies:** structured JSON/XML, no stack traces or secret values in the reviewed handlers; runtime 500s remain generic in production. The exceptions are listed under Finding #19 and the webhook log issue #8.
