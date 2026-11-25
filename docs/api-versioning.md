# API versioning and legacy response formats

How the Rust Worker reproduces Appwrite's `X-Appwrite-Response-Format` contract:
the version axis (`V16`–`V30`), request filters (`V16`–`V27`), the compatibility
policy, how to add a version, what is actually wired at runtime, and the exact
proof.

> **Snapshot.** Written against `work/migration-rust-cloudflare` at
> `b836f9f5c6` (2026-11-25T00:45Z). The branch was moving while this file was
> written. Re-run the `git grep` commands below before relying on the wiring
> table. No Worker build, no PHP runtime and no proof run was performed for this
> document; all claims are static unless marked "recorded".

Related documents, not duplicated here:

- [`api-compatibility.md`](api-compatibility.md) — the long-form audit of headers,
  aliases, cookies, scopes and the R1–R20 risk list. It predates the `compat`
  module; see [§9](#9-cross-check-with-docsapi-compatibilitymd).
- [`api-mapping.md`](api-mapping.md) — reference action → Worker handler map.
- [`sdk-api-coverage.md`](sdk-api-coverage.md) — the 789 locked SDK methods.
- [`releases.md`](releases.md) — the release rule that requires a new filter pair
  for every public API break.

## 1. The version contract

Appwrite versions both directions of an API request with one header:

| Item | Value | Source |
|---|---|---|
| Server/API version | `2.7.2` | `crates/fullboard/worker/src/http.rs` (`API_VERSION`), `app/init/constants.php` (`APP_VERSION_STABLE`) |
| Request header | `X-Appwrite-Response-Format` | read in `compat::Plan::negotiate` |
| Fallback when the header is absent or empty | `_APP_SYSTEM_RESPONSE_FORMAT` | same |
| Warning header when the client asks for a newer format | `X-Appwrite-Warning` | `handle_request` in `lib.rs` |
| Current format | `2.7.2` → only `V30` runs | `RESPONSE_BOUNDS` |

A filter is a **backward** mapper: `V16` converts the 1.4 shape to 1.3, `V27`
converts the 2.0 shape to 1.9.5. A request for an old format runs every bound
above that format, newest first for responses and oldest first for requests.

The reference registers one request filter and one response filter per bound in
`app/controllers/general.php`; the Worker mirrors the same bounds in
`crates/fullboard/worker/src/compat.rs`. The module is deliberately free of
`worker` types so it can be compiled and tested standalone.

## 2. Negotiation

### 2.1 Selection algorithm

`compat::Plan::negotiate(header, default, server_version)`:

1. Use the header when present and non-empty, else the configured default, else
   select nothing.
2. Parse the value as a dotted numeric version (`Version::parse`).
3. Select every response bound where `version < bound`; select every request
   bound where `version < bound`.
4. If the value is newer than `server_version`, build the warning message. If the
   value is not a dotted version, set `unknown`, select **no** filters, and still
   warn (current Worker behavior; see [§9 C5](#c5--malformed-header-semantics-are-unresolved)).

`Plan` also exposes `Selection::capture`, a `Copy` pair of bitmasks carried
through the request path. `format_plan`, `json_response_shaped` and
`request_error` in `http.rs` are the shared entry points.

### 2.2 PHP `version_compare` semantics

`Version` reproduces the parts of PHP's comparison that matter to the bounds:

- up to four numeric components; a missing component sorts **below** `0`
  (`2.8 < 2.8.0`, so `2.8` selects `V30`);
- build metadata is ignored (`2.7.2+sha`);
- a pre-release suffix only makes the version **older** (`2.7.2-rc` selects
  `V30`); the reference also ranks special forms (`dev < alpha < beta < rc <
  release`), which the Worker does not implement — it treats any non-numeric
  value as unknown (see [§9 C5](#c5--malformed-header-semantics-are-unresolved));
- a value that is not dotted numeric (for example `beta`, `1.9.x`, `latest`) is
  treated as unknown by the Worker.

### 2.3 Warning

When the requested format is newer than the server, the response carries:

```text
X-Appwrite-Warning: The current SDK is built for Appwrite <requested>. However,
the current Appwrite server version is <server>. Please downgrade your SDK to
match the Appwrite version: https://appwrite.io/docs/sdks
```

`handle_request` sets the header from the negotiated plan. The reference adds it
for every matched route but not for its own 404 early return; the Worker sets it
on every response, including a routed 404. That is a minor, documented difference.

## 3. Filters

### 3.1 Response filters (15)

| Bound | Filter | What it changes | Models |
|---|---|---|---|
| `< 2.8.0` | `V30` | removes the `ldap` auth method | project, projectList |
| `< 2.4.0` | `V29` | removes the `passkey` auth method | project, projectList |
| `< 2.3.0` | `V28` | adds `devKeys: []` | project, projectList |
| `< 2.0.0` | `V27` | `resourceId` → `functionId`, drops `resourceType`; flattens `parentResourceId:resourceId` and drops internal/destination fields | execution(List), migration(List) |
| `< 1.9.5` | `V26` | expands `authMethods`/`services`/`protocols`, auth-policy fields, legal metadata, OAuth providers, platforms, webhooks and keys | project, projectList |
| `< 1.9.4` | `V25` | `tokenURL` → `tokenUrl`, `userInfoURL` → `userInfoUrl` | oAuth2Oidc, oAuth2ProviderList |
| `< 1.9.3` | `V24` | reduces an ephemeral key to `{jwt, projectId}` | ephemeralKey |
| `< 1.9.2` | `V23` | drops membership `userPhone`; `smtpReplyToEmail` → `smtpReplyTo`; template `templateId` → `type`, `replyToEmail` → `replyTo`; mock `number` → `phone` | membership(List), project(List), emailTemplate, mockNumber |
| `< 1.9.1` | `V22` | drops per-protocol project flags; webhook `tls` → `security`, `authUsername` → `httpUser`, `authPassword` → `httpPass`, `secret` → `signatureKey` | project, webhook(List) |
| `< 1.9.0` | `V21` | native platform ids → `key`; `buildSpecification` → `specification`; drops `impersonator`; casts `$sequence` to int | platform*(List), project(List), user/account(List), function/site(List), document/row(List) |
| `< 1.8.0` | `V20` | **no-op in the reference**; nothing to port | — |
| `< 1.7.0` | `V19` | `deploymentId` → `deployment`; `sourceSize` → `size`, `buildDuration` → `buildTime`; proxy resource fields; drops variable `secret` | function(List), deployment(List), proxyRule(List), migration(List), project(List), providerRepository, templateVariable, variable(List) |
| `< 1.6.0` | `V18` | drops function `scopes`/`specification`; 4xx `completed` → `failed`, drops `scheduledAt`; drops `authMockNumbers`/`authSessionAlerts`; drops runtime `key` | function, execution, project, runtime |
| `< 1.5.0` | `V17` | `oAuthProviders` → `providers`; drops user `targets`/`mfa`, session `factors`/`secret`, webhook `enabled`/`logs`/`attempts`, token `phrase` | project(List), user(List), membership(List), session(List), webhook(List), token |
| `< 1.4.0` | `V16` | `buildLogs` → `buildStdout` (+ empty `buildStderr`), adds `buildSize` to `size`; execution `responseStatusCode`/`responseBody`/`logs`/`errors` → `statusCode`/`response`/`stdout`/`stderr`; cron schedule stamps; provider `key` → `name`, `domains: []`; variable `resourceId` → `functionId` | deployment(List), execution(List), function(List), project(List), variable(List) |

`V16`'s `schedulePrevious`/`scheduleNext` are computed from the function's cron
expression by `LegacyCron`: standard five fields, `@yearly`/`@monthly`/`@weekly`/
`@daily`/`@hourly`, ranges, lists, steps and month/weekday names, in UTC. `L`,
`W` and `#` are not supported; an unparseable or empty schedule emits `""`.

Families no reference filter touches (teams, files, buckets, messages,
collections, tables) pass through unchanged.

### 3.2 Request filters (12)

| Bound | Filter | What it changes | Reference actions |
|---|---|---|---|
| `< 1.4.0` | `V16` | `commands` derived from the runtime; execution `data` → `body` | `functions.create`, `functions.update`, `functions.createExecution` |
| `< 1.5.0` | `V17` | parses the pre-1.5 `equal("attr","value")` query grammar into JSON queries; drops `passwordAgain` | 26 list/get actions plus `account.updateRecovery` |
| `< 1.6.0` | `V18` | drops `otp`; `templateBranch` → `templateVersion` | `account.deleteMfaAuthenticator`, `functions.create` |
| `< 1.7.0` | `V19` | query attribute renames (`deployment`→`deploymentId`, `size`→`deploymentSize`, proxy resource fields); drops template repository fields and execution `search`; forces variable `secret=false`; download `type=output` | `functions.list`, `functions.listDeployments`, `functions.listExecutions`, `proxy.listRules`, `functions.create`, variable routes, `functions.getDeploymentDownload` |
| `< 1.8.0` | `V20` | default `select` of `*` plus every relationship key | `databases.getDocument`, `databases.listDocuments` |
| `< 1.9.0` | `V21` | id defaults (`unique()`), platform `key` → native field, list limits, template `version` → `type`/`reference`, `specification` → build/runtime specifications | project platform/key/variable/webhook routes, template deployments, function/site create/update |
| `< 1.9.1` | `V22` | service/protocol `status` → `enabled`, `realtime` → `websocket`; key scopes `[]`; webhook `security`/`httpUser`/`httpPass` → `tls`/`authUsername`/`authPassword` | `project.updateService`, `project.updateProtocol`, key create/update, webhook create/update |
| `< 1.9.2` | `V23` | template `type`/`replyTo` renames; membership `mfa` → `userMFA`; session alert `alerts` → `enabled`; limits `limit` → `total` (`0` → `null`) | email-template, SMTP, membership-privacy, session-alert, user/password/session-limit and auth-method routes |
| `< 1.9.3` | `V24` | `keyId` default `unique()`, `scopes: []` | `project.createStandardKey` |
| `< 1.9.4` | `V25` | `variableId` default `unique()` | `functions.createVariable`, `sites.createVariable` |
| `< 1.9.5` | `V26` | drops project metadata fields on create | `projects.create` |
| `< 2.0.0` | `V27` | splits `resourceId: "database:collection"` into `databaseId`/`collectionId`; `sessionId: "recent"` → `recent()` | migration createCSV/JSON import/export, `users.createJWT` |

A `RequestError::InvalidQuery` becomes `400 general_query_invalid` through
`http::request_error`, matching the reference message.

## 4. Supported / unsupported matrix

The filters are cumulative. This table is derived from `RESPONSE_BOUNDS` and
`REQUEST_BOUNDS` in `compat.rs`; the last column is the runtime state at the
anchor (see [§5](#5-runtime-wiring-at-the-anchor)).

| Requested format | Response filters | Request filters | Applied at anchor |
|---|---|---|---|
| absent or empty | none | none | current shape |
| `>= 2.8.0` | none (+ warning when `> 2.7.2`) | none | current shape |
| `2.4.0` – `2.7.2` | `V30` | none | project |
| `2.3.x` | `V29`, `V30` | none | project |
| `2.0.0` – `2.2.x` | `V28` – `V30` | none | project |
| `1.9.5` | `V27` – `V30` | `V27` | project (`V26` not selected) |
| `1.9.4` | `V26` – `V30` | `V26`, `V27` | project + `projects.create` |
| `1.9.3` | `V25` – `V30` | `V25` – `V27` | project + `projects.create` |
| `1.9.2` | `V24` – `V30` | `V24` – `V27` | project + `projects.create` |
| `1.9.1` | `V23` – `V30` | `V23` – `V27` | project + `projects.create` |
| `1.9.0` | `V22` – `V30` | `V22` – `V27` | project + `projects.create` |
| `1.8.x` | `V21` – `V30` | `V21` – `V27` | project + `projects.create` |
| `1.7.x` | `V19`, `V20`, `V21` – `V30` | `V20` – `V27` | project + `projects.create` |
| `1.6.x` | `V18` – `V30` | `V18` – `V27` | project + `projects.create` |
| `1.5.x` | `V17` – `V30` | `V17` – `V27` | project + `projects.create` |
| `1.4.x` | `V16` – `V30` | `V16` – `V27` | project + `projects.create` |
| `< 1.4.0` | all 15 | all 12 | project + `projects.create` |
| unknown (`beta`, `1.9.x`, `latest`) | none | none | current shape + warning |

Unsupported or intentionally absent:

- **Request filters above `V27`.** The reference stops at `< 2.0.0`; `V28`–`V30`
  are response-only.
- **`V20` response filters.** The reference `V20` is a no-op; the Worker keeps
  the empty arm.
- **Models without a reference filter.** Teams, files, buckets, messages,
  collections and tables are not in the 44-model union; they always return the
  current shape.
- **Unknown values.** The Worker applies no filter and warns. This is the compat
  module's tested behavior, but the reference may apply every filter instead; the
  two sources disagree ([§9 C5](#c5--malformed-header-semantics-are-unresolved)).

## 5. Runtime wiring at the anchor

Implemented is not the same as applied. At `b836f9f5c6`:

| Layer | State |
|---|---|
| `lib.rs` | declares `mod compat`; negotiates once per request in `handle_request`; sets `X-Appwrite-Warning` |
| `http.rs` | `format_plan`, `json_response_shaped`, `request_error` are the shared helpers |
| Response shaping | `project/model.rs` (single project), `project/directory.rs` (two call sites: project get and project list) |
| Request shaping | `project/directory/write.rs` (`projects.create`) |
| Everything else | implemented in `compat.rs`, no caller; handlers still return the current shape |

Per-route legacy logic also survives outside `compat`, which is why "implemented
in `compat.rs`" does not imply a route is shaped centrally:

- `project/compute/variables.rs` renders V19/V16 variable responses itself;
- `project/templates.rs` accepts a `Format` but ignores it;
- `project/directory/transfers.rs` and `project.rs` read a `Format`;
- `account/jwts.rs` reads the header directly for the legacy `sessionId: recent`.

Verify the current state with:

```sh
git grep -n "shape_response_selected\|shape_request_selected" -- crates/fullboard/worker/src
git grep -n "X-Appwrite-Warning" -- crates/fullboard/worker/src
```

The `compat` module keeps `#![allow(dead_code)]` while call sites are still
landing; remove it when the last family is wired.

## 6. Compatibility policy

The reference rule (`docs/releases.md`, release metadata gate): **every public
API break needs both a request filter and a response filter**, registered in
`app/controllers/general.php` for `x-appwrite-response-format`, unit-tested under
`tests/unit/Utopia/{Request,Response}/Filters`, and covered by an e2e test with
the header when routing, auth or persistence is involved.

The Worker follows the same rule with these constraints:

1. **Backward only.** A filter maps the current shape to an older one. Never
   change the current shape to satisfy an old client.
2. **Cumulative and ordered.** Response filters apply newest bound first
   (`V30` → `V16`); request filters oldest first (`V16` → `V27`). Renames compose:
   `V19` turns `sourceSize` into `size`, then `V16` adds `buildSize` to it.
3. **No header, no change.** An absent header must serialise exactly as
   `json_response` does; this is asserted by the harness.
4. **Match the reference byte for byte**, including the warning text, the
   `general_query_invalid` message, and the PHP comparison edge cases.
5. **Keep the module standalone.** `compat.rs` must not import `worker` types;
   the proof compiles it without the crate.
6. **Pin the server version.** `API_VERSION` and `APP_VERSION_STABLE` must change
   together. A mismatch shifts every bound.
7. **Do not run two expansions.** For projects, `compat`'s `V26` replaces the old
   `legacy_project`/`project_model` pair; do not reintroduce a second expansion.
8. **Respect the mask capacity.** `Selection` is two `u16` bitmasks: 16 filters
   per direction. There are 15 response filters, so one `V31` fits; a 17th
   requires widening `Selection` first.

## 7. Adding a new version

Worked example: the reference adds `V31` at bound `2.9.0` because a project
response field was removed. A write-side break would add a request filter too.

1. **Reference first.** Add `src/Appwrite/Utopia/Response/Filters/V31.php`
   (and `src/Appwrite/Utopia/Request/Filters/V31.php` if writes break), register
   `(2,9,0)` in `app/controllers/general.php`, and add the reference unit tests.
2. **Enum.** Add `V31` to `ResponseFilter` (and `RequestFilter`) in `compat.rs`.
   The enum's `as u8` value is the `Selection` bit index; append, never reorder.
3. **Bound.** Add `(Version::release(2, 9, 0), ResponseFilter::V31)` at the top of
   `RESPONSE_BOUNDS` (newest first). Request bounds go oldest first, so a new
   request bound is appended after `V27`.
4. **Implementation.** Add the `v31(model, value)` function and its arm in
   `shape_response_selected`; handle every list model via `handle_list` with the
   reference items key (`projects`, `users`, …). For requests, add
   `request_v31(action, params)` and its arm in `shape_request_selected`.
5. **Models and actions.** Use the reference names from
   `src/Appwrite/Utopia/Response.php` (`project`, `projectList`, …) and the
   reference action ids (`functions.create`, `project.createStandardKey`, …), not
   Worker route names.
6. **Context.** If the current model no longer carries a field the filter needs,
   add it to `compat::Context` or `ProjectRaw` rather than reading the database
   from the filter.
7. **Proof.** Add cases to the `#[cfg(test)]` module and, for the required
   matrix, to `fixtures/compat-proof.rs`. Cover: absent header, the new bound at
   its exact value and one patch below, a list model, and the request mapping.
8. **Capacity.** If `ResponseFilter` reaches a 17th variant, change `Selection`'s
   masks to `u32` (and its `1 <<` sites) before adding the variant.
9. **Wire it.** Response:
   `http::json_response_shaped(format.selection(), "<model>", &context, &data)`.
   Request: `compat::shape_request_selected(...)` before validation, mapping a
   `RequestError` through `http::request_error`.
10. **Docs.** Update this file's tables, the audit in
    [`api-compatibility.md`](api-compatibility.md), and record the break in the
    release notes.

## 8. Tests: `compat-proof.sh`

Exact command:

```sh
crates/fullboard/migration/fixtures/compat-proof.sh
```

Preconditions and mechanics:

- needs a `serde_json` rlib under `target/` (or `CARGO_TARGET_DIR`); build the
  dependencies once with
  `cargo +1.99.1 build -p fullboard-worker --offline --lib` if absent;
- compiles `crates/fullboard/worker/src/compat.rs` directly with
  `rustc --edition 2024 --test`, `-L dependency=<rlib dir>` and
  `--extern serde_json=<rlib>`; no Worker bundle, D1 or `worker` runtime;
- the harness is `crates/fullboard/migration/fixtures/compat-proof.rs`,
  which includes the module with `#[path = "../../worker/src/compat.rs"]`;
- runs with `--test-threads=1`; exits non-zero if no rlib is found or no
  candidate compiles, printing `<binary>.log`.

It runs **51 cases**: 43 `#[test]` functions in `compat.rs` plus the 8 harness
tests:

| Harness test | Asserts |
|---|---|
| `proof_absent_header_preserves_the_current_shape` | no filters, no warning, response and request untouched |
| `proof_v16_restores_the_1_3_deployment_and_execution` | all 15 response filters selected for `1.3.0`; deployment/execution renames; `data`→`body`; runtime `commands` |
| `proof_v27_restores_the_1_9_5_execution_and_migration` | `V27`–`V30`; `functionId`; flattened migration; `V24` key defaults; `users.createJWT recent`; `V22` webhook fields |
| `proof_v30_drops_only_ldap` | `2.7.2` selects `V30` only and leaves other current fields alone |
| `proof_newer_header_warns` | `2.8.0` warning text and no filter |
| `proof_unknown_version_applies_no_filter_and_warns` | `beta`, `1.9.x`, `latest` → `unknown`, no filters, warning |
| `proof_v24_v26_and_v21_legacy_shapes` | ephemeral key `{jwt, projectId}`, project `V26` expansion, platform `V21`, `$sequence` cast |
| `proof_request_defaults_from_the_report` | R4 hot spots: `variableId`, `secret=false`, download `type=output`, template/policy renames, platform key, `keyId` |

The 43 in-module tests cover negotiation, the PHP comparison edge cases
(`a_missing_component_sorts_below_zero`, `a_prerelease_sorts_below_its_release`),
each filter, the full request chain
(`the_full_request_chain_matches_the_legacy_write_contract`), the reference unit
vectors (`matches_the_reference_filter_unit_vectors`), and the no-filter
passthrough (`models_without_a_reference_filter_keep_the_current_shape`).

When adding a version, keep the count honest: 51 is the sum, not a magic number.

## 9. Cross-check with `docs/api-compatibility.md`

The audit document and the code disagree in several places. These are the
contradictions, with the state at `b836f9f5c6`; nothing here copies either claim
blindly.

### C1 — The audit contradicts itself on implementation status

`api-compatibility.md`'s status table says negotiation, response filters V16–V30
and request filters V16–V27 are **Implemented**, with 51 cases passing. Its
`§2.1`/`§2.2` matrices say the Worker has **no** response shaping for 32 of the
44 model constants and mark many request filters **Missing** or **Partial**.

Both are explainable by time: the table is a post-audit note, the matrices are
the audit snapshot. At the anchor, `compat.rs` implements all 15 response and 12
request filters, so the "Missing" labels are obsolete. "Implemented" still does
not mean every route applies them — see C4.

### C2 — The `V16` cron "known gap" is fixed

The audit says `V16`'s `schedulePrevious`/`scheduleNext` need the reference cron
evaluator and are emitted as empty strings. At the anchor, `v16_function` parses
the schedule with `LegacyCron` and formats both stamps in UTC; empty is now the
fallback for an empty or unparseable schedule, not the only behavior. The audit
statement is stale.

### C3 — Request-filter rows are stale

The audit marks `V16`, `V17`, `V18`, `V20` and `V25` request filters **Missing**
and `V19`/`V21`–`V24`/`V27` **Partial**. `compat.rs` has an arm for all twelve
bounds, including the legacy query grammar (`V17`), the relationship select
(`V20`), the migration split (`V27`) and the id defaults (`V24`/`V25`). The
module-level gap is closed; the route-level gap is C4.

### C4 — "The remaining step is per-route wiring" is still true, but smaller

The audit says the call sites are in `lib.rs`, `http.rs` and "one
`shape_request` call before validation per route", and that only six request
sites read the format header. At the anchor:

- negotiation and warning are wired centrally (`lib.rs`);
- `http.rs` provides the shaping helpers;
- project get/list and `projects.create` are wired;
- every other family still has no `shape_response`/`shape_request` caller;
- `mod compat` was missing from `lib.rs` in `504688b100` and its successor
  `afde8ac100`, and is present in `b836f9f5c6` — if a checkout predates the
  anchor, the project module's `crate::compat` import does not resolve.

The audit's four-family count is also stale: project now uses the shared shaper,
while compute variables, templates and transfers keep local logic.

### C5 — Malformed header semantics are unresolved

The audit (A5) says a malformed header **applies all filters in PHP** and none in
Rust, and asks to reject malformed values. `compat.rs` and its proof assert the
opposite reference behavior: that `version_compare` compares such a value as a
string sorting **above** every numeric bound, so no filter runs and the warning
is still emitted.

PHP's documented comparison is part-by-part, and a non-numeric part sorts below a
numeric one, so `beta` and `1.9.x` compare **below** `2.7.2` and the reference
would enter every `< bound` branch. That supports the audit, not the module.
This cannot be settled statically; verify before changing either side:

```sh
php -r 'var_dump(version_compare("beta", "2.7.2", "<"));'
php -r 'var_dump(version_compare("1.9.x", "2.7.2", "<"));'
```

If both print `true`, `Plan::negotiate`'s `unknown` branch and
`proof_unknown_version_applies_no_filter_and_warns` need to change.

### C6 — Counts that do agree

- 15 response filters (`V16`–`V30`) and 12 request filters (`V16`–`V27`);
- 44 models in the response-filter union, including list variants;
- 51 proof cases = 43 in-module + 8 harness;
- `V20` is a no-op in both the reference and `compat.rs`;
- both sides report `2.7.2` as the current version.

The audit's "77 request-filter endpoint mappings" and alias counts were not
re-derived here; treat them as audit-time measurements.

## 10. Known limits and open items

- **Wiring is partial.** Only project routes consume the new shapers. The 789
  SDK methods and the console call sites are covered by other audits, not by
  `compat`.
- **Warning on 404.** The Worker emits `X-Appwrite-Warning` on every response,
  including a routed 404; the reference skips its 404 early return.
- **Unknown values.** Worker behavior is no-filter + warning; reference behavior
  is disputed (C5).
- **Cron scope.** `LegacyCron` is UTC-only and does not support `L`, `W` or `#`.
- **Selection capacity.** 16 filters per direction; 15 response filters are in
  use.
- **No A/B run.** The proof compiles the module standalone; it does not compare
  a live Worker against the PHP reference. Per-route JSON key-set diffs against
  a running reference remain the acceptance test (see `api-compatibility.md`
  §10).
- **Audit drift.** `api-compatibility.md` is an audit snapshot, not a live
  status. When this file and the code disagree, the code and `compat-proof.sh`
  win; update the audit rather than copying it.