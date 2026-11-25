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
| `index_bg.wasm` SHA-256 | `0e2a202af7c20782b6847a950029805cee0f1cdcce90cd13d13b974147d5fa80` |
| `index_bg.wasm` size | 30,288,532 bytes |
| `index_bg.wasm` mtime | 2026-11-25T03:30:26Z |
| Commit at run start | `90867c1856` |
| Commit at run end | `e73dc85eb2` (HEAD advanced during the run; see caveats) |
| Migration files | 131 (`crates/fullboard/worker/migrations/*.sql`), applied per proof state |
| Wrangler | 4.166.0 (pinned, `--local`) |
| Node | v24.22.2 |
| Migration binary | `target/debug/fullboard-migration`, mtime 2026-11-25T02:51:32Z |
| Started | 2026-11-25T03:31:30Z |
| Finished | 2026-11-25T04:07:16Z |
| Mode | `--keep-going` |
| Work directory | `/tmp/fullboard-campaign-final5` |
| Runner log | `/tmp/opencode/final-campaign-final5.log` |
| Exit status | `1` (at least one proof failed) |

Command:

```sh
nice -n 10 bash crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign-final5 --keep-going
```

## Result

- **88 automated proofs**: 44 passed, 44 failed.
- **81 manual proofs**: not executed (13 `.mjs`, 68 `.sql`).
- **3 skipped seeds**: input-state files, not executable proofs.
- **172 inventory entries** in total.
- All automated proofs are `.mjs` (`mode: auto`); no `.sql` proof runs automatically.
- Of the 44 failures, 43 exited 1 with an assertion or explicit error; one
  (`videos-api-proof.mjs`) exited 143 (SIGTERM) with no assertion text.

## Automated results

| # | Proof | Status | First failure |
|---:|---|---|---|
| 1 | `abuse-proof.mjs` | passed | — |
| 2 | `abuse-writes-proof.mjs` | **failed** (exit 1) | guest_write_refused: expected 429, got 201: {"n":"guest-overflow","$id":"guest-overflow","$databaseId":"writes-db","$collectionId":"writes-items","$permissions":["read(\… |
| 3 | `access-proof.mjs` | passed | — |
| 4 | `account-auth-proof.mjs` | passed | — |
| 5 | `account-flow-proof.mjs` | **failed** (exit 1) | The expression evaluated to a falsy value: assert.ok(refreshStatuses.includes(200)) |
| 6 | `account-router-proof.mjs` | **failed** (exit 1) | impersonated session read: {"message":"The current user is not authorized to perform the requested action.","code":401,"type":"user_unauthorized","version":"2.7.2"} (401… |
| 7 | `alerts-proof.mjs` | passed | — |
| 8 | `auth-secrets-proof.mjs` | passed | — |
| 9 | `avatars-proof.mjs` | **failed** (exit 1) | PUT /v1/teams/photo-team/photo: 404 {"message":"Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version.… |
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
| 21 | `database-aggregate-vector-proof.mjs` | **failed** (exit 1) | GET /databases/aggregate-db/collections/movies/documents: expected 200, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error"… |
| 22 | `database-bulk-concurrency-proof.mjs` | passed | — |
| 23 | `database-pagination-proof.mjs` | passed | — |
| 24 | `database-query-operators-proof.mjs` | **failed** (exit 1) | /databases/query-operators-db/collections/articles/indexes/fts_title did not become available |
| 25 | `database-relation-integrity-proof.mjs` | **failed** (exit 1) | POST /databases/relation-db/collections/parents/attributes/relationship: expected 202, got 400: {"message":"Invalid `type` param","code":400,"type":"general_argument_inv… |
| 26 | `database-relation-join-proof.mjs` | **failed** (exit 1) | POST /account/sessions/email: expected 200, got 201: {"$id":"6b065859eb9880914259","$createdAt":"2026-11-25T03:39:05.930Z","$updatedAt":"2026-11-25T03:39:05.930Z","expir… |
| 27 | `database-transaction-lifecycle-proof.mjs` | **failed** (exit 1) | Expected values to be strictly deep-equal: actual   'create', !== expected   'increment', |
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
| 38 | `messaging-delivery-hardening-proof.mjs` | **failed** (exit 1) | Timed out waiting for a terminal status for scheduled |
| 39 | `messaging-dispatch-proof.mjs` | **failed** (exit 1) | Message did not reach a final delivery state for topic-collision |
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
| 69 | `session-lifecycle-proof.mjs` | **failed** (exit 1) | PATCH /account/sessions/6b065c313ff735a753c3: expected 200, got 409: {"message":"The session or provider settings changed concurrently. Retry the request.","code":409,"t… |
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
`stderr.log`/`stdout.log` under `/tmp/fullboard-campaign-final5/proofs/<name>/`.

### `abuse-writes-proof.mjs` — exit 1

- First failure: guest_write_refused: expected 429, got 201: {"n":"guest-overflow","$id":"guest-overflow","$databaseId":"writes-db","$collectionId":"writes-items","$permissions":["read(\"any\")"],"$createdAt":"2026-11-25T03:32:01.665Z","$updatedAt":"2026-11-25T03:32:01.665Z","$sequence":"243"} (201 !== 429)
- Evidence:
  ```text
  201 !== 429
  ```
- Location: `abuse-writes-proof.mjs:316:3`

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

- First failure: PUT /v1/teams/photo-team/photo: 404 {"message":"Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.","code":404,"type":"general_route_not_found","version":"2.7.2"} (404 !== 200)
- Evidence:
  ```text
  404 !== 200
  ```
- Location: `avatars-proof.mjs:949:22`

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

### `database-aggregate-vector-proof.mjs` — exit 1

- First failure: GET /databases/aggregate-db/collections/movies/documents: expected 200, got 500: {"message":"An internal server error occurred.","code":500,"type":"general_server_error","version":"2.7.2"}
- Location: `database-aggregate-vector-proof.mjs:128:12`

### `database-query-operators-proof.mjs` — exit 1

- First failure: /databases/query-operators-db/collections/articles/indexes/fts_title did not become available
- Location: `database-query-operators-proof.mjs:175:3`

### `database-relation-integrity-proof.mjs` — exit 1

- First failure: POST /databases/relation-db/collections/parents/attributes/relationship: expected 202, got 400: {"message":"Invalid `type` param","code":400,"type":"general_argument_invalid","version":"2.7.2"}
- Location: `database-relation-integrity-proof.mjs:122:3`

### `database-relation-join-proof.mjs` — exit 1

- First failure: POST /account/sessions/email: expected 200, got 201: {"$id":"6b065859eb9880914259","$createdAt":"2026-11-25T03:39:05.930Z","$updatedAt":"2026-11-25T03:39:05.930Z","expire":"2027-11-25T03:39:05.930Z","userId":"join-client","provider":"email","providerUid":"join-proof@example.test","ip":"127.0.0.1","countryCode":"ch","factors":["password"],"providerAccessToken":"","providerAccessTokenExpiry":"","providerRefreshToken":"","osCode":"","osName":"","osVersion":"","clientType":"","clientCode":"","clientName":"","clientVersion":"","clientEngine":"","clientEngineVersion":"","deviceName":"","deviceBrand":"","deviceModel":"","mfaUpdatedAt":"","countryName":"Switzerland","userName":"Join client","current":true,"secret":""}
- Location: `database-relation-join-proof.mjs:141:19`

### `database-transaction-lifecycle-proof.mjs` — exit 1

- First failure: Expected values to be strictly deep-equal: actual   'create', !== expected   'increment',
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

### `messaging-delivery-hardening-proof.mjs` — exit 1

- First failure: Timed out waiting for a terminal status for scheduled
- Location: `messaging-delivery-hardening-proof.mjs:327:21`

### `messaging-dispatch-proof.mjs` — exit 1

- First failure: Message did not reach a final delivery state for topic-collision
- Location: `messaging-dispatch-proof.mjs:249:18`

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

- First failure: PATCH /account/sessions/6b065c313ff735a753c3: expected 200, got 409: {"message":"The session or provider settings changed concurrently. Retry the request.","code":409,"type":"general_conflict","version":"2.7.2"}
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
`/tmp/fullboard-campaign-final5/summary.md`.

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
2. **The tree moved during the run.** The run started at `90867c1856` (fixtures tree
   `3190d22a7a4a8bed1d6749267914622943d0ee73`) and HEAD advanced to `e73dc85eb2` at
   03:41:28Z (fixtures tree `0a8443114bb852ee126cdd6282e22b2cd4d8cd63`). That commit
   edited `database-relation-integrity-proof.mjs` and `database-relation-join-proof.mjs`
   — both of which had already failed earlier in the run — and changed
   `worker/src/schema_writes.rs` and `worker/src/schema_writes/jobs.rs`, code that is
   **not** in the measured bundle. Results therefore mix one bundle with two fixture
   trees; a frozen re-run is required before quoting them as the state of `e73dc85eb2`.
3. **The bundle predates HEAD.** After `e73dc85eb2`, `worker/src` differs from the measured
   bundle by those two files, so bundle freshness no longer holds against HEAD.
4. **Operator binary freshness was not re-established.** `fullboard-migration` was used with
   mtime 2026-11-25T02:51:32Z. Proofs that invoke it ran against that binary, not one
   rebuilt from the measured commit.
5. **One proof was terminated by signal.** `videos-api-proof.mjs` exited 143 (SIGTERM);
   nothing in the runner or its log records who sent the signal, so its result is
   inconclusive rather than a clean assertion failure.
6. Counts describe this inventory only. Re-derive with
   `crates/fullboard/migration/run-local-campaign.sh --list`.


## Post-run targeted reruns (build15/17, 04:15–04:17Z)

The final5 run used bundle build15. Two additional bundles were built afterwards to
carry fixes found while triaging the failures, and a targeted rerun selected the
previously failing proofs:

- Bundle build17: `index_bg.wasm` SHA-256 `ddef6725332925a1…`, 30,288,583 bytes, 04:12Z.
- Command: `run-local-campaign.sh … --keep-going --only <8 proofs>`.
- Result: **2 passed, 6 failed** on that selected set.

| Proof | Targeted result | First failure |
|---|---|---|
| `database-relation-integrity-proof.mjs` | **passed** | — (the `relationType` parameter is now accepted) |
| `database-relation-join-proof.mjs` | failed | attribute create rejected a missing `required`; fixed in build18 and pending re-run |
| `database-query-operators-proof.mjs` | failed | `distanceLessThan` returned `400 general_query_invalid` |
| `messaging-dispatch-proof.mjs` | failed | `unexpected MQTT packet 4 !== 13` (the delivery CTE `project_id` bug is fixed, the MQTT frame assertion still fails) |
| `messaging-delivery-hardening-proof.mjs` | failed | see its log |
| `compute-runtime-proof.mjs` | failed | `no such table: platform_catalog_sequences` in the proof's own migration splitter |
| `compute-models-proof.mjs` | failed | created function `$createdAt` is not ISO 8601 |
| `avatars-proof.mjs` | failed | `PUT /v1/teams/:teamId/photo` returns `404 general_route_not_found` |

These reruns do **not** change the final5 pass/fail counts above; they are recorded so
that the fixes already landed are not reported as still failing. The candidate is not
parity evidence and none of the 150 registered parity manifests was executed.

### Build18 follow-up (04:22Z)

Build18 (`index_bg.wasm` 30,288,728 bytes, SHA-256 `fd5c2918fb28d276…`) made the
optional attribute `required` flag default to false. Re-running the relation-join
proof after that fix advances past attribute provisioning and fails later: the API-key
join returns an empty list (`API key sees both joined orders`). This is a candidate
behaviour finding, not a harness error, and remains open.

### Build18–20 fixes (04:22–04:44Z)

- `required` on attribute create now defaults to false; `relationType` is accepted.
- Fulltext schema jobs bind the correct parameter counts, and the aggregate `GROUP BY`/`HAVING`
  tail is placed after the source predicates (the previous SQL had `... HAVING ... FROM ...`,
  which returned 500). The aggregate proof now gets past the group-by request and fails later
  at a VectorsDB collections scope.
- The avatars alias proof passed the route and failed only on alias/canonical byte equality.
- The messaging delivery CTE now selects `project_id`; the proof reaches MQTT and fails on a
  frame assertion.
Final build20: `index_bg.wasm` 30,289,510 bytes, SHA-256 `3e93ac1c215337b8…`, 04:44Z.
