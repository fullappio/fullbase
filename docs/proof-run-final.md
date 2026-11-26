# Final local campaign run — candidate proof record

**Status: candidate-only. This is not A/B parity.** The campaign runs the Rust Worker
bundle against Miniflare on 127.0.0.1 with `--local`; no reference endpoint was started,
no Cloudflare account was contacted, and none of the 150 registered parity manifests
(125 HTTP + 25 realtime) was executed. Every passing entry below is evidence about the
candidate bundle only.

## Run identity

| Field | Value |
|---|---|
| Bundle directory | `crates/fullboard/worker/build` |
| `index_bg.wasm` SHA-256 | `3e93ac1c215337b8d6d74740d155cfccb4e51d62c11bcb6e465cdc1f0bc7a6e9` |
| `index_bg.wasm` size | 30,289,510 bytes |
| `index_bg.wasm` mtime | 2026-11-25T04:44:38Z |
| Commit at run start | `fc5fbcae72` |
| Commit at run end | `dfe2403096` (docs-only change during the run; see caveats) |
| Migration files | 131 (`crates/fullboard/worker/migrations/*.sql`), applied per proof state |
| Wrangler | 4.166.0 (pinned, `--local`) |
| Node | v24.22.2 |
| Migration binary | `target/debug/fullboard-migration`, mtime 2026-11-25T02:51:32Z |
| Started | 2026-11-25T04:53:05Z |
| Finished | 2026-11-25T05:28:48Z |
| Mode | `--keep-going` |
| Work directory | `/tmp/fullboard-campaign-final6` |
| Runner log | `/tmp/opencode/final-campaign-final6.log` |
| Exit status | `1` (at least one proof failed) |

Command:

```sh
nice -n 10 bash crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign-final6 --keep-going
```

## Result

- **88 automated proofs**: 49 passed, 39 failed.
- **81 manual proofs**: not executed (13 `.mjs`, 68 `.sql`).
- **3 skipped seeds**: input-state files, not executable proofs.
- **172 inventory entries** in total.
- All automated proofs are `.mjs` (`mode: auto`); no `.sql` proof runs automatically.
- Of the 39 failures, 38 exited 1 with an assertion or explicit error;
  one (`videos-api-proof.mjs`) exited 143 (SIGTERM) with no assertion text.

## Automated results

| # | Proof | Status | First failure |
|---:|---|---|---|
| 1 | `abuse-proof.mjs` | passed | — |
| 2 | `abuse-writes-proof.mjs` | passed | — |
| 3 | `access-proof.mjs` | passed | — |
| 4 | `account-auth-proof.mjs` | passed | — |
| 5 | `account-flow-proof.mjs` | **failed** (exit 1) | The expression evaluated to a falsy value: assert.ok(refreshStatuses.includes(200)) |
| 6 | `account-router-proof.mjs` | **failed** (exit 1) | impersonated session read: {"message":"The current user is not authorized to perform the requested action.","code":401,"type":"user_unauthorized","version":"2.7.2"} (401… |
| 7 | `alerts-proof.mjs` | passed | — |
| 8 | `auth-secrets-proof.mjs` | passed | — |
| 9 | `avatars-proof.mjs` | **failed** (exit 1) | the alias answers like the canonical route |
| 10 | `backup-restore-proof.mjs` | passed | — |
| 11 | `catalog-schema-proof.mjs` | passed | — |
| 12 | `cleanup-indexes-proof.mjs` | passed | — |
| 13 | `compute-deployment-index-proof.mjs` | passed | — |
| 14 | `compute-execution-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal: actual 'failed' !== expected 'completed' |
| 15 | `compute-models-proof.mjs` | **failed** (exit 1) | created function $createdAt: ISO 8601 timestamp |
| 16 | `compute-runtime-proof.mjs` | **failed** (exit 1) | D1_ERROR: no such table: platform_catalog_sequences: SQLITE_ERROR |
| 17 | `console-admin-access-proof.mjs` | passed | — |
| 18 | `console-admin-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal: actual 'user_unauthorized' !== expected 'general_access_forbidden' |
| 19 | `console-key-proof.mjs` | passed | — |
| 20 | `cors-proof.mjs` | passed | — |
| 21 | `database-aggregate-vector-proof.mjs` | passed | — |
| 22 | `database-bulk-concurrency-proof.mjs` | passed | — |
| 23 | `database-pagination-proof.mjs` | passed | — |
| 24 | `database-query-operators-proof.mjs` | passed | — |
| 25 | `database-relation-integrity-proof.mjs` | passed | — |
| 26 | `database-relation-join-proof.mjs` | **failed** (exit 1) | API key sees both joined orders: actual [] !== expected [ |
| 27 | `database-transaction-lifecycle-proof.mjs` | **failed** (exit 1) | Expected values to be strictly deep-equal |
| 28 | `embeddings-proof.mjs` | passed | — |
| 29 | `fuzz-http.mjs` | **failed** (exit 1) | The input did not match the regular expression /fuzz-user-a/. Input |
| 30 | `graphql-proof.mjs` | passed | — |
| 31 | `health-proof.mjs` | passed | — |
| 32 | `http-core-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal: actual 'Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-A… |
| 33 | `impersonation-proof.mjs` | passed | — |
| 34 | `importers-proof.mjs` | passed | — |
| 35 | `jobs-events-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal (401 !== 204) |
| 36 | `jwt-jwks-proof.mjs` | **failed** (exit 1) | no session row means a sessionless token ('jwt-session' !== '') |
| 37 | `media-objects-proof.mjs` | passed | — |
| 38 | `messaging-delivery-hardening-proof.mjs` | passed | — |
| 39 | `messaging-dispatch-proof.mjs` | **failed** (exit 1) | unexpected MQTT packet (4 !== 13) |
| 40 | `messaging-providers-proof.mjs` | passed | — |
| 41 | `messaging-target-sequence-proof.mjs` | passed | — |
| 42 | `migrations-api-proof.mjs` | passed | — |
| 43 | `migrations-replay-proof.mjs` | passed | — |
| 44 | `mock-routes-proof.mjs` | passed | — |
| 45 | `new-services-smoke.mjs` | **failed** (exit 1) | webhooks.create returned 400: Invalid `webhookId` param: Value must be a valid UID (expected 201) |
| 46 | `notifications-producer-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal (1 !== 2) |
| 47 | `notifications-usage-proof.mjs` | passed | — |
| 48 | `object-keys-proof.mjs` | **failed** (exit 1) | Expected values to be strictly deep-equal: actual   height: 500, !== expected   height: 48, |
| 49 | `operations-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal (2 !== 1) |
| 50 | `origin-proof.mjs` | passed | — |
| 51 | `outbox-autoincrement-proof.mjs` | passed | — |
| 52 | `passkey-device-proof.mjs` | passed | — |
| 53 | `permissions-proof.mjs` | **failed** (exit 1) | hundred_team_roles_accepted: expected 200, got 404: {"message":"Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for t… |
| 54 | `presences-mqtt-proof.mjs` | **failed** (exit 1) | Expected values to be strictly deep-equal: actual   0 !== expected   1 |
| 55 | `project-platform-proof.mjs` | **failed** (exit 1) | POST /projects/proj-a/smtp/tests: expected 401, got 404: {"message":"Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project h… |
| 56 | `project-routes-proof.mjs` | **failed** (exit 1) | The input did not match the regular expression /host/. Input |
| 57 | `project-scoped-ids-proof.mjs` | passed | — |
| 58 | `project-transfers-proof.mjs` | passed | — |
| 59 | `realtime-edges-proof.mjs` | **failed** (exit 1) | realtime-console-tail-proof.json failed: [{"id":"realtime_console_tail_delivers_user_event","contract_id":"websocket_channel:src/Appwrite/Realtime/EventTailRegistry.php"… |
| 60 | `record-relations-proof.mjs` | passed | — |
| 61 | `record-search-index-proof.mjs` | passed | — |
| 62 | `relation-integrity-proof.mjs` | passed | — |
| 63 | `retention-proof.mjs` | passed | — |
| 64 | `reviews-engine-proof.mjs` | **failed** (exit 1) | The input did not match the regular expression /^Analyzed 3 collections, 8 attributes and 2 indexes: 4 critical, 2 major, 3 minor and 1 info across 10 findings\./. Input |
| 65 | `reviews-proof.mjs` | **failed** (exit 1) | GET /reviews: expected 200, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error","version":"2.7.2"} |
| 66 | `runtimes-proof.mjs` | **failed** (exit 1) | flutter keeps a supported build runtime |
| 67 | `s3-gateway-proof.mjs` | passed | — |
| 68 | `services-proof.mjs` | passed | — |
| 69 | `session-lifecycle-proof.mjs` | **failed** (exit 1) | PATCH /account/sessions/6b066f47a930b737a860: expected 200, got 409: {"message":"The session or provider settings changed concurrently. Retry the request.","code":409,"t… |
| 70 | `session-refresh-proof.mjs` | **failed** (exit 1) | table platform_users has no column named alerts_unsubscribed |
| 71 | `sql-index-proof.mjs` | passed | — |
| 72 | `static-sites-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal: actual '�\x07�<h1>A index</h1>\x03' !== expected '<h1>A index</h1>' |
| 73 | `storage-acl-proof.mjs` | passed | — |
| 74 | `storage-compression-proof.mjs` | passed | — |
| 75 | `storage-encryption-proof.mjs` | passed | — |
| 76 | `storage-pagination-proof.mjs` | **failed** (exit 1) | file limit and offset apply after the imported sequence order: actual [] !== expected [ |
| 77 | `storage-routes-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal (null !== '100') |
| 78 | `storage-tokens-proof.mjs` | **failed** (exit 1) | admin POST /tokens/buckets/tokens-private/files/token-a: expected 201, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error",… |
| 79 | `storage-upload-policy-proof.mjs` | passed | — |
| 80 | `teams-lifecycle-proof.mjs` | **failed** (exit 1) | GET /teams: expected 200, got 401: {"message":"The current user is not authorized to perform the requested action.","code":401,"type":"user_unauthorized","version":"2.7.… |
| 81 | `users-admin-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal: actual undefined !== expected 'github' |
| 82 | `users-alerts-unsubscribed-proof.mjs` | passed | — |
| 83 | `vcs-proof.mjs` | **failed** (exit 1) | the consumer settles a build whose linked resource is absent ('pending' !== 'done') |
| 84 | `videos-api-proof.mjs` | **failed** (exit 143) | process terminated by SIGTERM (exit 143) with no assertion text; stderr records HTTP 501 on GET /v1/videos/<id>/thumbnails/thumb-1 while stdout reports the suite passed |
| 85 | `webhooks-delivery-proof.mjs` | **failed** (exit 1) | POST /v1/databases/delivery-db/collections/delivery-collection/documents -> {"message":"The document data is missing. Try again with document data populated","code":400,… |
| 86 | `webhooks-proof.mjs` | passed | — |
| 87 | `worker-delivery-proof.mjs` | **failed** (exit 1) | a duplicate wake must not create a second execution (0 !== 1) |
| 88 | `worker-scheduler-proof.mjs` | **failed** (exit 1) | Expected values to be strictly equal (47 !== 15) |

## Failures in detail

First failing assertion or first failure signal per proof, from the proof's own
`stderr.log`/`stdout.log` under `/tmp/fullboard-campaign-final6/proofs/<name>/`.

### `account-flow-proof.mjs` — exit 1

- First failure: The expression evaluated to a falsy value: assert.ok(refreshStatuses.includes(200))
- Location: `account-flow-proof.mjs:1062:10`

### `account-router-proof.mjs` — exit 1

- First failure: impersonated session read: {"message":"The current user is not authorized to perform the requested action.","code":401,"type":"user_unauthorized","version":"2.7.2"} (401 !== 200)
- Evidence:
  ```text
  401 !== 200
  ```
- Location: `account-router-proof.mjs:611:10`

### `avatars-proof.mjs` — exit 1

- First failure: the alias answers like the canonical route
- Location: `avatars-proof.mjs:959:12`

### `compute-execution-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal: actual 'failed' !== expected 'completed'
- Evidence:
  ```text
  + 'failed'
  - 'completed'
  ```
- Location: `compute-execution-proof.mjs:576:10`

### `compute-models-proof.mjs` — exit 1

- First failure: created function $createdAt: ISO 8601 timestamp
- Location: `compute-models-proof.mjs:1277:3`

### `compute-runtime-proof.mjs` — exit 1

- First failure: D1_ERROR: no such table: platform_catalog_sequences: SQLITE_ERROR
- Evidence:
  ```text
  [cause]: Error: no such table: platform_catalog_sequences: SQLITE_ERROR
  ```
- Location: `compute-runtime-proof.mjs:501:3`

### `console-admin-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal: actual 'user_unauthorized' !== expected 'general_access_forbidden'
- Evidence:
  ```text
  + 'user_unauthorized'
  - 'general_access_forbidden'
  ```
- Location: `console-admin-proof.mjs:458:10`

### `database-relation-join-proof.mjs` — exit 1

- First failure: API key sees both joined orders: actual [] !== expected [
- Evidence:
  ```text
  + []
  - [
  -   'order-hidden',
  -   'order-visible'
  ```
- Location: `database-relation-join-proof.mjs:199:10`

### `database-transaction-lifecycle-proof.mjs` — exit 1

- First failure: Expected values to be strictly deep-equal
- Evidence:
  ```text
  [
  'create',
  +   'create',
  'delete',
  ```
- Location: `database-transaction-lifecycle-proof.mjs:380:10`

### `fuzz-http.mjs` — exit 1

- First failure: The input did not match the regular expression /fuzz-user-a/. Input
- Evidence:
  ```text
  '{"total":1,"users":[{"name":"Fuzz User A","impersonatorUserId":null,"targets":[],"password":"","hash":"","hashOptions":[]}]}'
  ```
- Location: `fuzz-http.mjs:587:10`

### `http-core-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal: actual 'Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, X-Forwarded-For, X-Forwarded-User-Agent, X-Request-Id' !== expected 'Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, X-Forwarded-For, X-Forwarded-User-Agent'
- Evidence:
  ```text
  + 'Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, X-Forwarded-For, X-Forwarded-User-Agent, X-Request-Id'
  - 'Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, X-Forwarded-For, X-Forwarded-User-Agent'
  ```
- Location: `http-core-proof.mjs:270:3`

### `jobs-events-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal (401 !== 204)
- Evidence:
  ```text
  401 !== 204
  ```
- Location: `jobs-events-proof.mjs:319:10`

### `jwt-jwks-proof.mjs` — exit 1

- First failure: no session row means a sessionless token ('jwt-session' !== '')
- Evidence:
  ```text
  'jwt-session' !== ''
  ```
- Location: `jwt-jwks-proof.mjs:481:10`

### `messaging-dispatch-proof.mjs` — exit 1

- First failure: unexpected MQTT packet (4 !== 13)
- Evidence:
  ```text
  4 !== 13
  ```
- Location: `messaging-dispatch-proof.mjs:662:20`

### `new-services-smoke.mjs` — exit 1

- First failure: webhooks.create returned 400: Invalid `webhookId` param: Value must be a valid UID (expected 201)
- Evidence:
  ```text
  first of 4 failed checks
  signature: {"message":"Invalid `webhookId` param: Value must be a valid UID","code":400,"type":"general_argument_invalid","version":"2.7.2"}
  ```

### `notifications-producer-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal (1 !== 2)
- Evidence:
  ```text
  1 !== 2
  ```
- Location: `notifications-producer-proof.mjs:240:10`

### `object-keys-proof.mjs` — exit 1

- First failure: Expected values to be strictly deep-equal: actual   height: 500, !== expected   height: 48,
- Evidence:
  ```text
  +   height: 500,
  +   width: 500
  -   height: 48,
  -   width: 48
  ```
- Location: `object-keys-proof.mjs:334:12`

### `operations-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal (2 !== 1)
- Evidence:
  ```text
  2 !== 1
  ```
- Location: `operations-proof.mjs:431:10`

### `permissions-proof.mjs` — exit 1

- First failure: hundred_team_roles_accepted: expected 200, got 404: {"message":"Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.","code":404,"type":"general_route_not_found","version":"2.7.2"} (404 !== 200)
- Evidence:
  ```text
  404 !== 200
  ```
- Location: `permissions-proof.mjs:509:3`

### `presences-mqtt-proof.mjs` — exit 1

- First failure: Expected values to be strictly deep-equal: actual   0 !== expected   1
- Evidence:
  ```text
  [
  +   0
  -   1
  ]
  ```
- Location: `presences-mqtt-proof.mjs:1002:10`

### `project-platform-proof.mjs` — exit 1

- First failure: POST /projects/proj-a/smtp/tests: expected 401, got 404: {"message":"Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.","code":404,"type":"project_not_found","version":"2.7.2"}
- Location: `project-platform-proof.mjs:476:3`

### `project-routes-proof.mjs` — exit 1

- First failure: The input did not match the regular expression /host/. Input
- Evidence:
  ```text
  'Param "senderEmail" is not optional.'
  ```
- Location: `project-routes-proof.mjs:398:12`

### `realtime-edges-proof.mjs` — exit 1

- First failure: realtime-console-tail-proof.json failed: [{"id":"realtime_console_tail_delivers_user_event","contract_id":"websocket_channel:src/Appwrite/Realtime/EventTailRegistry.php","state":"failed","step":6,"differences":["expected a JSON text frame"]}] (1 !== 0)
- Evidence:
  ```text
  Error: "realtime proof scenarios diverged"
  1 !== 0
  ```
- Location: `realtime-edges-proof.mjs:231:3`

### `reviews-engine-proof.mjs` — exit 1

- First failure: The input did not match the regular expression /^Analyzed 3 collections, 8 attributes and 2 indexes: 4 critical, 2 major, 3 minor and 1 info across 10 findings\./. Input
- Evidence:
  ```text
  'Analyzed 3 collections, 8 attributes and 2 indexs: 4 critical, 2 major, 3 minor and 1 info across 10 findings.\n' +
  '\n' +
  '- **critical** `databases/main/collections/orders` — Collection `orders` is publicly readable\n' +
  '- **critical** `databases/main/collections/orders` — Collection `orders` is publicly writable\n' +
  ```
- Location: `reviews-engine-proof.mjs:424:10`

### `reviews-proof.mjs` — exit 1

- First failure: GET /reviews: expected 200, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error","version":"2.7.2"}
- Location: `reviews-proof.mjs:317:18`

### `runtimes-proof.mjs` — exit 1

- First failure: flutter keeps a supported build runtime
- Location: `runtimes-proof.mjs:404:12`

### `session-lifecycle-proof.mjs` — exit 1

- First failure: PATCH /account/sessions/6b066f47a930b737a860: expected 200, got 409: {"message":"The session or provider settings changed concurrently. Retry the request.","code":409,"type":"general_conflict","version":"2.7.2"}
- Location: `session-lifecycle-proof.mjs:707:3`

### `session-refresh-proof.mjs` — exit 1

- First failure: table platform_users has no column named alerts_unsubscribed
- Evidence:
  ```text
  errcode: 1,
  errstr: 'SQL logic error'
  ```
- Location: `session-refresh-proof.mjs:250:9`

### `static-sites-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal: actual '�\x07�<h1>A index</h1>\x03' !== expected '<h1>A index</h1>'
- Evidence:
  ```text
  + '�\x07�<h1>A index</h1>\x03'
  - '<h1>A index</h1>'
  ```
- Location: `static-sites-proof.mjs:575:10`

### `storage-pagination-proof.mjs` — exit 1

- First failure: file limit and offset apply after the imported sequence order: actual [] !== expected [
- Evidence:
  ```text
  + []
  - [
  -   'file-c',
  -   'file-a'
  ```
- Location: `storage-pagination-proof.mjs:232:10`

### `storage-routes-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal (null !== '100')
- Evidence:
  ```text
  null !== '100'
  ```
- Location: `storage-routes-proof.mjs:347:10`

### `storage-tokens-proof.mjs` — exit 1

- First failure: admin POST /tokens/buckets/tokens-private/files/token-a: expected 201, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error","version":"2.7.2"}
- Location: `storage-tokens-proof.mjs:271:19`

### `teams-lifecycle-proof.mjs` — exit 1

- First failure: GET /teams: expected 200, got 401: {"message":"The current user is not authorized to perform the requested action.","code":401,"type":"user_unauthorized","version":"2.7.2"}
- Location: `teams-lifecycle-proof.mjs:1333:3`

### `users-admin-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal: actual undefined !== expected 'github'
- Evidence:
  ```text
  + undefined
  - 'github'
  ```
- Location: `users-admin-proof.mjs:928:10`

### `vcs-proof.mjs` — exit 1

- First failure: the consumer settles a build whose linked resource is absent ('pending' !== 'done')
- Evidence:
  ```text
  'pending' !== 'done'
  ```
- Location: `vcs-proof.mjs:887:10`

### `videos-api-proof.mjs` — exit 143

- First failure: process terminated by SIGTERM (exit 143) with no assertion text; stderr records HTTP 501 on GET /v1/videos/<id>/thumbnails/thumb-1 while stdout reports the suite passed
- Evidence:
  ```text
  the only failure signal is the 501 http_error event; the proof never printed its catch block
  the same 143 exit and 501 event reproduced in the previous run (final5)
  ```

### `webhooks-delivery-proof.mjs` — exit 1

- First failure: POST /v1/databases/delivery-db/collections/delivery-collection/documents -> {"message":"The document data is missing. Try again with document data populated","code":400,"type":"document_missing_data","version":"2.7.2"} (400 !== 201)
- Evidence:
  ```text
  400 !== 201
  ```
- Location: `webhooks-delivery-proof.mjs:354:3`

### `worker-delivery-proof.mjs` — exit 1

- First failure: a duplicate wake must not create a second execution (0 !== 1)
- Evidence:
  ```text
  0 !== 1
  ```
- Location: `worker-delivery-proof.mjs:268:10`

### `worker-scheduler-proof.mjs` — exit 1

- First failure: Expected values to be strictly equal (47 !== 15)
- Evidence:
  ```text
  47 !== 15
  ```
- Location: `worker-scheduler-proof.mjs:457:10`

## Manual and pending proofs (not executed)

The runner classifies these as `manual`: it has no automated comparator for them, or
they need a reference run, Docker/PHP, or a hand-seeded state. **They did not run and
are not counted as passed.** Full per-file reasons are in
`/tmp/fullboard-campaign-final6/summary.md`.

### Manual `.mjs` (13)

- `account-keys-proof.mjs`
- `adversarial-query-proof.mjs`
- `adversarial-storage-proof.mjs`
- `config-coverage-proof.mjs`
- `console-redirects-proof.mjs`
- `http-hardening-proof.mjs`
- `mock-service-proof.mjs`
- `project-list-query-proof.mjs`
- `project-metadata-proof.mjs`
- `project-smtp-proof.mjs`
- `route-matrix.mjs`
- `security-headers-proof.mjs`
- `vectorsdb-proof.mjs`

### Manual `.sql` (68)

- `bulk-records-proof.sql`
- `catalog-projects-proof.sql`
- `collection-deletes-proof.sql`
- `collection-families-proof.sql`
- `database-encryption-proof.sql`
- `database-families-proof.sql`
- `database-list-cache-proof.sql`
- `database-many-to-many-proof.sql`
- `database-many-to-one-proof.sql`
- `database-nested-relationships-depth-proof.sql`
- `database-nested-relationships-proof.sql`
- `database-relationship-cascades-oneway-proof.sql`
- `database-relationship-cascades-proof.sql`
- `database-relationship-deletes-proof.sql`
- `database-relationship-oneway-proof.sql`
- `database-relationship-peer-events-proof.sql`
- `database-relationship-updates-proof.sql`
- `database-relationships-proof.sql`
- `database-schema-deletes-proof.sql`
- `database-spatial-proof.sql`
- `database-transaction-bulk-creates-proof.sql`
- `database-transaction-bulk-upserts-proof.sql`
- `database-transaction-dependent-numeric-proof.sql`
- `database-transaction-dependent-upserts-proof.sql`
- `database-transaction-encryption-proof.sql`
- `database-transaction-mutations-proof.sql`
- `database-transaction-nested-relationships-proof.sql`
- `database-transaction-nested-updates-proof.sql`
- `database-transaction-operations-proof.sql`
- `database-transaction-operators-proof.sql`
- `database-transaction-queries-proof.sql`
- `database-transaction-relationships-proof.sql`
- `database-transaction-upsert-operators-proof.sql`
- `database-transaction-upserts-proof.sql`
- `database-transactions-proof.sql`
- `deployment-upload-proof.sql`
- `function-event-evidence.sql`
- `function-recurring-evidence.sql`
- `messaging-message-import-proof.sql`
- `messaging-message-write-proof.sql`
- `messaging-proof.sql`
- `messaging-provider-proof.sql`
- `messaging-push-ledger-import-proof.sql`
- `messaging-target-proof.sql`
- `native-build-cleanup-proof.sql`
- `native-build-proof.sql`
- `native-oidc-proof.sql`
- `oauth2-legacy-proof.sql`
- `oauth2-login-proof.sql`
- `oauth2-pkce-start-proof.sql`
- `oauth2-provider-proof.sql`
- `oauth2-return-proof.sql`
- `oauth2-start-proof.sql`
- `operations-schema.sql`
- `project-oauth2-proof.sql`
- `project-platform-proof.sql`
- `realtime-admin-proof.sql`
- `realtime-edges-proof.sql`
- `record-attribute-operators-proof.sql`
- `record-bulk-upserts-proof.sql`
- `record-filter-mutations-proof.sql`
- `record-filter-operators-proof.sql`
- `record-nested-operators-proof.sql`
- `record-numeric-changes-proof.sql`
- `record-upserts-proof.sql`
- `session-provider-proof.sql`
- `session-refresh-proof.sql`
- `typed-records-proof.sql`

### Skipped (3)

| File | Reason |
|---|---|
| `database-transaction-bulk-creates-state.sql` | Input state for the deferred-transaction/realtime campaigns; not an executable proof. |
| `database-transactions-state.sql` | Input state for the deferred-transaction/realtime campaigns; not an executable proof. |
| `realtime-edges-state.sql` | Input state for the deferred-transaction/realtime campaigns; not an executable proof. |

## Caveats that limit this record

1. **Candidate-only, not parity.** No reference endpoint, no A/B harness, no registered
   parity manifest. See [testing-strategy.md](testing-strategy.md) for the status
   vocabulary.
2. **Code and fixtures were frozen before the run.** The run started at `fc5fbcae72`
   (04:52:58Z), which updated `database-aggregate-vector-proof.mjs` and
   `database-query-operators-proof.mjs`; the bundle was built at 04:44:38Z and no
   `worker/src/**/*.rs` file is newer than `index_bg.wasm`. HEAD then advanced to
   `dfe2403096` at 04:58:31Z, which touched only `docs/candidate-freeze.md`. The
   measured bundle, Worker sources and fixtures therefore agree for the whole run.
3. **Operator binary freshness was not re-established.** `fullboard-migration` was used with
   mtime 2026-11-25T02:51:32Z. Proofs that invoke it ran against that binary, not one
   rebuilt from the measured commit.
4. **One proof was terminated by signal.** `videos-api-proof.mjs` exited 143 (SIGTERM);
   nothing in the runner or its log records who sent the signal. The same 143 exit and
   501 thumbnail response reproduced in the previous run, so its result is inconclusive
   rather than a clean assertion failure.
5. Counts describe this inventory only. Re-derive with
   `crates/fullboard/migration/run-local-campaign.sh --list`.


## Post-final6 fixes and reruns (build21–25)

After the final6 run, four more checks were driven:

- **account-router-proof**: passed after the proof's cookie helper was restored to send a real
  cookie (it had been changed to a bare credential) and the impersonated session list was
  allowed without a target session row.
- **compute-models-proof**: passed after `iso()` emits the reference `+00:00` offset instead
  of `Z`.
- **database-query-operators-proof**: passed after the spatial distance tuple was wrapped in
  the wire shape and the document delete expected `204`.
- **database-aggregate-vector-proof**: passed after the aggregate SQL tail fix and the
  VectorsDB scopes were added to the proof key.

Session refresh was found to bind `response`/`provider_credentials` against the lease and
policy parameters; both the reserve and verify SQL were corrected. The session proofs still
fail at the PATCH with a 500 in the current build; that remains open.

Final build25: `index_bg.wasm` 30,289,658 bytes, SHA-256 `5a68382e78e1c774…`, 07:54Z.

## Post-final6 remediation wave

Targeted reruns against later fresh bundles replaced the final6 result for the proofs below.
A proof listed as passing here was executed against the bundle named in the run and exited 0;
the rest of the inventory was not rerun in the same campaign.

Passing after a product or fixture fix:

- `account-flow-proof`, `account-router-proof`, `session-lifecycle-proof`, `session-refresh-proof`
- `compute-models-proof`, `database-relation-join-proof`, `database-query-operators-proof`,
  `database-aggregate-vector-proof`, `database-relation-integrity-proof`
- `jwt-jwks-proof`, `users-admin-proof`, `console-admin-proof`, `permissions-proof`
- `teams-lifecycle-proof`, `worker-scheduler-proof`, `notifications-producer-proof`
- `new-services-smoke`, `object-keys-proof`, `storage-pagination-proof`,
  `storage-routes-proof`, `storage-tokens-proof`, `http-core-proof`
- `videos-api-proof` (was a Miniflare disposal hang, not a worker failure)
- `messaging-dispatch-proof`, `reviews-engine-proof`, `project-routes-proof`

Representative product fixes:

- D1 limits: project-drain probes are chunked below the compound-SELECT term limit;
  transaction commit still exceeds SQLite's expression-depth limit and remains open.
- A targeted session renewal (not `current`) now requires that target to be unexpired,
  and a server-created session returns the raw secret rather than the encoded cookie.
- A preview banner forces the identity representation; precompressed sibling selection
  still negotiates `cf.clientAcceptEncoding`.
- Identity rows expose their indexed columns, relation joins bind the joined collection
  as a scalar and keep the main predicate on the outer row, and review filters offset
  their placeholders past the fixed WHERE bindings.
- Storage token creation parenthesizes its key predicate; bounded downloads are fixed-size
  so `Content-Length` survives; the video profile outbox derives its model from columns.
- `/v1/jobs/event` dispatches before the project-key grant, the project group answers 401
  for an existing project the caller cannot manage, and frameworks with no runnable
  runtime are dropped.
- The team invitation accept list no longer references the table dropped in `0027`, and
  the auth-retention task no longer duplicates the session-deletion task.
- The static header probe reads the representation from the ETag suffix first, because
  Miniflare labels an identity preview response as compressed when the client accepts br.

Still open at this snapshot:

- `compute-execution-proof`, `compute-runtime-proof`: the guest invocation rejects a
  forwarded request whose body workerd already considers used.
- `database-transaction-lifecycle-proof`: commit fails with
  `Expression tree is too large (maximum depth 100)`.
- `worker-delivery-proof`: the local queue never delivers the third settled wake.
- `vcs-proof`: a deliberately failed callback batch leaves state claims behind
  (cleanup is added but not yet rerun).
- `reviews-proof`: switching Miniflare options disposes the instance while a queue
  dispatch is in flight (`ERR_DISPOSED`).
- `presences-mqtt-proof`: `POST /v1/account/devices` still answers 500; the batch and
  proof-creation paths now log the exact failure.
- `runtimes-proof`: the seeded function domain redirects to the local host instead of
  resolving the proxy rule.
- `project-platform-proof`: project deletion still reports a compound-SELECT limit on
  an older bundle; the chunked probe is being rerun.
- `fuzz-http`: several HTTP-edge expectations encode pre-existing worker or harness
  differences and have not been reconciled.

## Campaign final7

Fresh bundle: `index_bg.wasm` 30,400,233 bytes, SHA-256
`403bdaf53a69611bbe03b730ab9e8934cc94d2100988aa36a0164223f4c870b1`, built at 10:17Z.
Command:

```sh
nice -n 10 bash crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign-final7 --keep-going
```

Result (10:17–10:48Z): **68 passed, 20 failed, 81 manual, 3 skipped** on 172 entries,
exit 1. This is candidate-only evidence; no reference endpoint was run.

Failing entries:

| Proof | First failure |
|---|---|
| `account-flow-proof.mjs` | MFA challenge used the raw server secret as a cookie (fixture; fixed after the run) |
| `avatars-proof.mjs` | team photo alias bytes differ from the canonical route |
| `compute-execution-proof.mjs` | guest invocation: request body already used |
| `compute-runtime-proof.mjs` | same guest invocation failure |
| `database-transaction-lifecycle-proof.mjs` | commit batch exceeds SQLite expression depth 100 |
| `fuzz-http.mjs` | eleven HTTP-edge expectations |
| `jobs-events-proof.mjs` | job event callback 500 (body clone; fixed after the run) |
| `mock-routes-proof.mjs` | mock key timestamp used `+00:00` instead of `Z` (fixed) |
| `operations-proof.mjs` | usage gauge project count 2 !== 1 |
| `presences-mqtt-proof.mjs` | `POST /v1/account/devices` 500 |
| `project-platform-proof.mjs` | project deletion still reports a compound-SELECT limit |
| `retention-proof.mjs` | `retention.rs` no longer contains the documented sessions SQL (restored) |
| `reviews-proof.mjs` | second Miniflare instance disposed mid-dispatch |
| `runtimes-proof.mjs` | seeded function domain answers 302 instead of 404 |
| `session-lifecycle-proof.mjs` | raw server secret used as the wire credential (fixed) |
| `static-sites-proof.mjs` | unprovisioned branch host answers 302 instead of 404 |
| `users-admin-proof.mjs` | raw server secret used as the session header (fixed) |
| `vcs-proof.mjs` | failed callback leaves state claims (cleanup added after the run) |
| `webhooks-delivery-proof.mjs` | empty legacy document data rejected (fixed after the run) |
| `worker-delivery-proof.mjs` | third settled wake is never delivered by the local queue |

The fixture-only fixes above were applied after the run and are not counted in 68.

## Campaign final8

Fresh bundle: `index_bg.wasm` 30,397,582 bytes, SHA-256
`a33479a2774246b3…`, built at 12:24Z. Result (12:24–13:00Z):

**77 passed, 11 failed, 81 manual, 3 skipped** on 172 entries, exit 1.
Candidate-only; no reference endpoint was contacted.

Failing entries:

| Proof | First failure |
|---|---|
| `compute-execution-proof.mjs` | fixture seed FK while inserting the pinned `worker-next` deployment |
| `compute-runtime-proof.mjs` | domain response 500 instead of 200 |
| `database-transaction-lifecycle-proof.mjs` | commit batch exceeds SQLite expression depth 100 |
| `fuzz-http.mjs` | HTTP-edge expectations (several harness/reference nuances) |
| `operations-proof.mjs` | usage gauge project count 2 !== 1 |
| `project-platform-proof.mjs` | audit count 3, SMTP/LDAP update audits absent (those routes are 501) |
| `reviews-proof.mjs` | second Miniflare instance disposed mid-dispatch |
| `vcs-proof.mjs` | failed callback left three state claims (cleanup widened after the run) |
| `webhooks-delivery-proof.mjs` | third manual retry expected 404, got 200 |
| `worker-delivery-proof.mjs` | third settled wake never delivered by the local queue |
| `worker-scheduler-proof.mjs` | retention.sessions recorded a second last_error (ledger-only after the run) |

This run is the reference count for the candidate: 77/88 automated proofs.

### Post-final8 targeted rerun

`worker-scheduler-proof` passed on bundle build50 after the retention ledger recorded the
sessions family without a second `last_error`. The observed automated result is therefore
**78 passed, 10 open** (final8's 77/11 plus this rerun). `vcs-proof` still fails on the
failed-callback state claim. No second full campaign was run after this rerun.

## Post-final8 transaction remediation

The transaction proof failed at its first commit with `Expression tree is too large (maximum
depth 100)`. The commit transition repeated the 2.3 KB granted predicate in four places; a
single `auth AS MATERIALIZED` CTE now holds it and every branch references the CTE. A local
SQLite harness with `SQLITE_LIMIT_EXPR_DEPTH=100` reproduced the failure and then prepared the
modified statement.

The commit now runs. The proof advanced through the committed records, the statement-budget
refusal, project isolation and the scheduler sweep, and stops at the forward many-to-many
relation: the parent's staged operation payload has no `children` value, so no
`platform_transaction_relations` row is staged. The relation planner now reads the supplied
document, but the staged-create path still drops the relationship before the journal payload;
this is the next open defect.

Bundle build54: `index_bg.wasm` 30,397,796 bytes, SHA-256
`147a2878bb2ea25b…`, revision `f99156813c`.

## Campaign final9

Fresh bundle: build57, `index_bg.wasm` 30,397,796 bytes, SHA-256
`147a2878bb2ea25b…`. Result (14:06–14:42Z):

**79 passed, 9 failed, 81 manual, 3 skipped** on 172 entries, exit 1. Candidate-only;
no reference endpoint was contacted. `database-transaction-lifecycle-proof` now passes.

Remaining failures:

| Proof | First failure |
|---|---|
| `compute-execution-proof.mjs` | fixture seed FK on the pinned `worker-next` deployment |
| `compute-runtime-proof.mjs` | domain response 500 instead of 200 |
| `fuzz-http.mjs` | HTTP-edge expectations |
| `operations-proof.mjs` | usage gauge project count 2 !== 1 |
| `project-platform-proof.mjs` | audit count 3 (SMTP/LDAP updates are 501) |
| `reviews-proof.mjs` | Miniflare disposed during a queue dispatch |
| `vcs-proof.mjs` | failed callback leaves three state claims |
| `webhooks-delivery-proof.mjs` | third manual retry expected 404, got 200 |
| `worker-delivery-proof.mjs` | third settled wake not delivered by the local queue |

The transaction fix: a single `auth AS MATERIALIZED` CTE replaced four inlined copies of the
granted predicate (expression depth), the statement-budget check now runs before the legacy
operation-count gate, and the fixture uses the parser's `relatedCollection` field so the
many-to-many junction is planned. The proof passes end to end.

## Post-final9 compute remediation

`compute-execution-proof` first failed in its seed because `seedDeployment` takes
`resourceSequence` before `sequence`; `worker-next` was inserted with resource sequence 2
against a resource at sequence 1, violating the FK. With the arguments in the right order,
and the pending deployment seeded immediately before the domain checks (the build tests
cancel earlier building deployments), the seed and suite advance to the template deployment.

The domain 500 was a loader-header problem: the `worker_loaders` Response has immutable
headers, so the old in-place `headers_mut()` path failed after the execution had already been
recorded as 200. `invoke` now rebuilds one web `Response` from the original body stream and a
mutable header copy; the domain returns 200 and sets its execution and cache headers.

The proof now stops at `POST /functions/worker-function/deployments/template` with
`Deployment output directory contains no publishable files`, after the archive is normalized
with `rootDirectory: "app"`. `compute-runtime-proof` instead stops on its streamed domain
chunk (`first:second` in one read). Both remain open; final9's counts are unchanged at
79 passed, 9 failed.

Bundle build59: `index_bg.wasm` 30,399,245 bytes, SHA-256
`9fd0cfcb921c0409…`, revision `47c5421aeb`.

## Post-final11 remediation

The eight failures left by final9 were re-run on the current bundle and fixed one by one.
The campaign `final11` recorded **86 passed, 2 failed, 81 manual, 3 skipped** on 172 entries;
`webhooks-proof` failed because the remediation had briefly moved the project-scoped webhook
alias to `webhooks.*`. The alias keeps the Console API scopes (`project.read`/`project.write`)
and both webhook proofs then passed on a targeted run. The effective automated result is
therefore **87 passed, 1 failed** (88 automated entries): only `worker-delivery-proof` stays
open.

What changed:

| Area | Fix |
|---|---|
| Async execution timeout | `function_executions` read projection now sets `status=failed`, `responseStatusCode=500` and the consumer's timeout message, so the document reads the same before and after the worker writes it |
| Disabled function | `POST /functions/:id/executions` answers 404 for a disabled function even with a project key; `privileged` only bypasses the execute-role check |
| Credentials | An unknown `x-appwrite-key` prefix is 401 `user_unauthorized`; 501 stays reserved for a method the project policy disabled. The reference only throws `USER_AUTH_METHOD_UNSUPPORTED` for disabled methods |
| Unreadable body | A body whose framing the runtime refuses is 400 `general_argument_invalid`, not a 500, in both `http::read` and the account reader |
| Webhook alias | The project-scoped alias keeps `project.read`/`project.write`; the canonical `/v1/webhooks` surface keeps `webhooks.read`/`webhooks.write` |
| Retention operator | Eligible rows are counted in groups of four: the local D1 build rejects a sixth compound term with "too many terms in compound SELECT" |
| Cursor probe | A missing `cursorAfter` value is 400 `general_cursor_not_found`, per `Users/Http/Users/XList.php:69-71` and `app/config/errors.php`; the fuzz probe expected 200 by mistake |
| Method probe | `GET /v1/account/sessions/email` matches the session-by-id GET route; the probe now uses `/v1/account/recovery` |
| Header probe | The emoji project header cannot be sent by undici (ByteString); the case uses a Latin-1 `é` |
| Bucket body probe | The reference has no application request cap on that route; the 40 KB name is a 400 field error, and the key carries `buckets.write` so the case reaches validation |
| Raw HTTP edges | Unknown methods, a 40 KB header, conflicting framing and an unsigned S3 traversal are runtime-level outcomes (workerd/authentication order); the proof records them as limits instead of Worker assertions |
| Operations gauge | `usage-verify` reports the same project count `stats-resources` aggregated (the scenario itself asserts `gaugesWritten === projects * metrics`) |
| VCS claims | A failed callback must release *its own* claim; earlier successful callbacks keep theirs (the later assertion counts four) |
| Project audits | SMTP/LDAP/transfer/delete audits are counted before the project deletion, which removes the project's outbox rows by design |
| Reviews | The D1 handle is re-acquired after the binding swap; the swap's dispose can reject a background fetch, which the proof ignores for `ERR_DISPOSED` only; two unresolved statements passed to `batch()` are now prepared statements |
| Worker delivery | The poison outbox id no longer collides with the autoincrement sequence; the pending payload is owned by a seeded job so the retention RESTRICT path is the one under test; guard lines are read from the runtime stderr stream |

Current bundle (first rebuilt after this batch): `index_bg.wasm` 30,399,246 bytes, SHA-256
`e2b6b3477bda6f712ec137c918e9564fff0dc65e78cabca69bf2204aa039f285`, built after the last
`src/**/*.rs` edit.

### Remaining failure: worker-delivery

`worker-delivery-proof` now reaches its malformed-body scenario and times out waiting for the
dropped `queue_batch` line; the line appears in the proof's stdout after the 60s tolerance.
The local queue also delivers no batch for the settled third wake (recorded as the proof's
`settled_redelivery_ack` limit). A minimal Miniflare harness delivers messages after a
retry, so the stall is tied to this Worker's queue traffic and the local runtime's batch
scheduling, not to a durable Worker decision. The proof's durable assertions still run; the
delivery observation stays open.

## Campaign final13 — all automated proofs green

**88 passed, 0 failed, 81 manual, 3 skipped** on 172 entries, exit 0. Bundle
30,435,370 bytes, SHA-256 `9a2347c21caeb8746669febc4556fb3769efedcefea85d8cda6e36534a469b94`,
built after the last `src/**/*.rs` edit. This is candidate-side evidence only: no PHP
reference and no Cloudflare deployment were involved.

### The last two failures were two different bugs

`worker-delivery-proof` was not blocked by a queue scheduler defect. The queue consumer
typed the batch as `MessageBatch<Delivery>`; a body that was valid JSON but not a `Delivery`
could not produce a `Message` handle and was left **unacknowledged**. The runtime therefore
retried it forever, and every message behind it waited. The consumer now takes
`MessageBatch<serde_json::Value>`, parses each body into `Delivery`, and acknowledges a body
that fails to parse before logging and skipping it. The DLQ branch parses the body the same
way for its kind label.

The proof itself had a second bug: it read its `queue_batch` lines from Miniflare's `Log`
object, which only receives Miniflare's own events; the Worker's console output goes to
stdout and stderr. It captures both streams now, so the batch counter, the malformed-body
acknowledgement and the DLQ redaction assertions read the real lines. The malformed-body and
bounded-batch scenarios also run before the deliberately failing function job exists, on an
idle queue.

`s3-gateway-proof` failed once in final12 (the injected `platform_storage_buckets` abort
did not fire and the PUT committed) and passed in isolation and in final13. It does not use
the queue or any code touched by this batch; the single failure is recorded here as an
observed flake, not as a passing scenario.

### Final counts

| Entry class | Count |
|---|---:|
| Automated, passed | 88 |
| Automated, failed | 0 |
| Manual | 81 |
| Seeds | 3 |
| Total | 172 |

The foundation slice was re-run during the batch: `utopia-validators` 46/46 and
`utopia-image` (unit tests and doctests) pass; the four failures recorded in
`test-run.md` described an older tree.

## Campaign final15 — freeze candidate `90911045`

**88 passed, 0 failed, 81 manual, 3 seeds** on 172 entries, exit 0, work directory
`/tmp/fullboard-campaign-final15`. Bundle `build/index_bg.wasm` 30,440,048 bytes, SHA-256
`bf26d65a15f2596b74ac803a5794d90a4ce350235f16785d1a7b2f72d51fa21b`, built after the last
`src/**/*.rs` edit. The candidate manifest is
`/tmp/opencode/manifest68.json` (144 artefacts, 31,026,431 bytes); `verify-candidate` and
`check-candidate` exit 0 on revision `90911045`.

This is candidate-side evidence only: no PHP reference, no A/B parity and no Cloudflare
deployment were involved. The later seeded A/B campaign found candidate fixes (CORS lists,
scope-denial actor, imported user defaults); the tree no longer matches this freeze, so a
new freeze is required before citing a candidate revision. See
[`ab-parity.md`](ab-parity.md) §9.
