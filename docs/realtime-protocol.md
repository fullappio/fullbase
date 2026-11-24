# Realtime and MQTT protocol conformance

**Status:** read-only audit, 2026-11-24. No code, configuration, scenario, RFC or other
document was changed. This report is the only artifact.

**Candidate:** `crates/fullboard/worker` (`realtime.rs`, `realtime/**`, `mqtt.rs`, `mqtt/**`)
plus the Worker entry points in `crates/fullboard/worker/src/lib.rs`.

**Reference:** the PHP tree in this checkout — `app/realtime.php`, `app/mqtt.php`,
`src/Appwrite/Realtime/**`, `src/Appwrite/Mqtt/**`,
`src/Appwrite/Messaging/Adapter/Realtime.php`, and `packages/mqtt`. The reference E2E suites
(`tests/e2e/Services/Realtime`, `tests/e2e/Services/Mqtt`) and the local candidate proofs
(`crates/fullboard/migration/fixtures/realtime-edges-proof.*`) were used as wire-contract
evidence. The proofs are candidate-only evidence, not a reference comparison.

**Deployment caveat:** anything tagged `[D]` depends on the Cloudflare deployment rather than
on the protocol code: TLS termination, Spectrum TCP ingress, client-IP headers, Durable Object
placement and the reference's multi-worker pool layout. These are called out in §7.

---

## 0. Bottom line

The implementation covers the main SDK path well: project isolation, session/JWT auth, the
`connected`/`pong`/`response`/`event`/`error` frame family, database/document/row/file/user/team/
presence channels, MQTT enhanced-auth CONNECT, SUBACK/QoS capping, keep-alive, D1-backed replay
cursors and project-scoped topic checks all match the reference's shape.

The material divergences are concentrated in five areas:

1. **Revocation ordering.** A connection whose session, block state or admin membership is
   revoked is closed *before* the event that ended its access is delivered, while the reference
   deliberately delivers first and closes after. See `RT-01`.
2. **Realtime cursors.** Re-subscribing an existing subscription and in-band re-authentication
   both move the subscription cursor to "now", silently dropping already-published events.
   See `RT-02`.
3. **Console/admin realtime is largely absent.** Console event families (projects, executions,
   deployments, schema changes, reports, videos, rules, migrations, monitors) are not built, and
   `console.tail.*` is rejected unconditionally. See `RT-04`, `RT-05`.
4. **MQTT is a push-only, MQTT-5-auth-only broker.** MQTT 3.1.1 has no usable credential path;
   inbound PUBLISH is validated and discarded without PUBACK/routing; QoS 2 is not implemented;
   will and retained messages are ignored. See `MQ-01`, `MQ-02`, `MQ-04`, `MQ-05`.
5. **Limits and error frames intentionally differ from the reference in several places**
   (120 messages/min, 512 KB frames, generic connection-limit errors, close-code normalization).
   These are pinned by the candidate proof and are safe only if they are product decisions, not
   accidental drift. See `RT-08`, `RT-11`, `RT-12`.

---

## 1. Inventory and counts

### 1.1 Files read

| Candidate file | Lines | Role |
|---|---:|---|
| `crates/fullboard/worker/src/realtime.rs` | 1,283 | Durable Object, connect/auth, frames, delivery loop, limits, close codes |
| `crates/fullboard/worker/src/realtime/protocol.rs` | 338 | channel/query parsing, matching, errors |
| `crates/fullboard/worker/src/realtime/delivery.rs` | 660 | outbox projection, ACL audience, event/channel names |
| `crates/fullboard/worker/src/mqtt.rs` | 445 | MQTT Durable Object, CONNECT/SUBSCRIBE/PUBLISH dispatch, keep-alive |
| `crates/fullboard/worker/src/mqtt/packet.rs` | 429 | MQTT 3.1.1/5 framing and packet encoding |
| `crates/fullboard/worker/src/mqtt/subscriptions.rs` | 410 | topic lookup, cursors, replay, QoS 1 in-flight |
| `crates/fullboard/worker/src/mqtt/auth.rs` | 145 | identity, connection leases, rate limits |
| `crates/fullboard/worker/src/mqtt/tcp.rs` | 127 | raw TCP transport |
| `crates/fullboard/worker/src/mqtt/tcp/websocket.rs` | 89 | WebSocket upgrade over the TCP socket |

The realtime surface is 3 files and 2,281 lines; the MQTT surface is 6 files and 1,645 lines;
the entry points are `crates/fullboard/worker/src/lib.rs:66-68` (`connect`) and
`crates/fullboard/worker/src/lib.rs:81-89` (fetch).

| Reference artifact | Lines / files | Role |
|---|---|---|
| `app/realtime.php` | 1,570 | Swoole realtime daemon: connect, auth, message dispatch, close, presence |
| `src/Appwrite/Realtime/**` | 11 files | dispatcher, handlers, validators, event-tail registry |
| `src/Appwrite/Messaging/Adapter/Realtime.php` | 1,435 | channel/query construction, subscriber matching, event names |
| `src/Appwrite/Mqtt/Handler.php` | 1,031 | MQTT policy: auth, subscribe, replay, deliver, revoke |
| `src/Appwrite/Mqtt/Event/Handler.php` | 189 | MQTT pub/sub bridge (revoke/unsubscribe/deliver) |
| `packages/mqtt/src/**` | 32 files | packet codec, server, store, Swoole adapters |

### 1.2 Transports and entry paths

| # | Path | Candidate | Reference |
|---|---|---|---|
| 1 | Realtime | WebSocket upgrade on `/v1/realtime` → `Realtime` DO | WebSocket on the realtime Swoole server |
| 2 | MQTT WebSocket | `/v1/mqtt`, `/mqtt`, or `/` with `Sec-WebSocket-Protocol: mqtt` → `MqttBroker` DO | MQTT WebSocket listener, default port 8083 |
| 3 | MQTT WebSocket over TCP | Raw TCP port 8084 is upgraded in `tcp/websocket.rs` | — |
| 4 | MQTT raw TCP | `#[event(connect)]` → `mqtt::tcp::accept` | MQTT TCP listener, default port 1883 |

Reference transport count is 3 (realtime WS, MQTT TCP, MQTT WS); candidate entry paths are 4
because MQTT WebSocket exists both as a fetch/DO route and as a TCP-upgrade route. **MQTT TCP has
no production ingress configured** — see `[D-2]`.

### 1.3 Frame and packet inventory

| Domain | Type | Candidate handles | Reference handles |
|---|---|---:|---:|
| Realtime | client→server frames | 5 (`ping`, `authentication`, `subscribe`, `unsubscribe`, `presence`) | 5 |
| Realtime | server→client frames | 5 (`connected`, `pong`, `response`, `event`, `error`) | 5 |
| MQTT | control packet types (MQTT 5) | 12 of 15 | 12 of 15 |
| MQTT | client→server packets | 8 (`CONNECT`, `PUBLISH`, `PUBACK`, `SUBSCRIBE`, `UNSUBSCRIBE`, `PINGREQ`, `DISCONNECT`, `AUTH`) | 8 |
| MQTT | server→client packets | 8 (`CONNACK`, `PUBLISH`, `PUBACK`, `SUBACK`, `UNSUBACK`, `PINGRESP`, `DISCONNECT`, `AUTH`) | 8 |
| MQTT | QoS 2 handshake packets | 0 (`PUBREC`, `PUBREL`, `PUBCOMP` absent) | 0 |
| MQTT | protocol levels parsed | 2 (4, 5) | 2 (3.1.1, 5.0) |
| MQTT | protocol levels usable for auth | 1 (5, enhanced auth only) | 1 (5, enhanced auth only) |
| MQTT | auth methods | 2 (`appwrite-session`, `appwrite-jwt`) | 2 |
| Realtime | event families delivered | 8 event prefixes (6 case families: `users`, `teams`, `presences`, `documents`, `rows`, `files`; the database prefixes cover legacy and typed documents/vectors) | 16 event prefixes across 13 case families (`users`, `teams`, `projects`, `databases` with legacy/tables/documents/vectors, `buckets`, `functions`, `sites`, `reports`, `presences`, `videos`, `rules`, `migrations`, `monitors`) |
| Realtime | subscription modes | 2 (URL channels, in-band `subscribe`) | 2 |

### 1.4 Limits

| Limit | Candidate | Reference | Notes |
|---|---:|---:|---|
| Realtime frame bytes | 512,000 | 64,000 (`package_max_length`) | `RT-11` |
| Realtime messages/minute/connection | 120 | 32 (when abuse is enabled) | `RT-11`; candidate proof pins 120 with abuse disabled |
| Realtime subscriptions/connection | 100 | 100 | match |
| Realtime channels/connection | 100 | 100 | match |
| Realtime queries/connection | 100 | 100 | match |
| Realtime channels per subscription | 100 | 100 | reference has a more specific error |
| Realtime subscriptions per batch | 100 | 100 | match |
| Realtime query bytes | 4,096 | 4,096 | match |
| Realtime channel bytes | 512 | no per-channel cap | `RT-20` |
| Realtime connections/project | 2,048 | ~1,200 per worker | `[D-1]` |
| Realtime connections/user | 32 | 32 per worker | `[D-1]` |
| Realtime guest connections/network | 128 | 128 per worker/IP | `[D-1]`, `RT-18` |
| Realtime connect attempts/IP | none | 128/minute (when abuse is enabled) | `RT-10` |
| MQTT packet bytes | 64,000 default | 64,000 default | match |
| MQTT WebSocket chunk | 128,000 (2× packet) | 64,000 package | `MQ-13` |
| MQTT connections/user | 32 | 32 per worker (reference allows 33 due `>` test) | candidate is exact |
| MQTT filters/SUBSCRIBE | 100 | 100 | match |
| MQTT keep-alive cap | 1,200 s | 1,200 s | match |
| MQTT reconnect grace | 45 s | 30 s | `MQ-18` |
| MQTT replay depth | 5 | 5 | match |
| MQTT replay retention | 7 days | 7 days | match |
| MQTT live delivery poll | 3 s | push/pub-sub, immediate | `MQ-08` |

### 1.5 Credential surface

| Surface | Candidate | Reference |
|---|---|---|
| Realtime project session | `a_session_{project}` cookie, `_legacy` cookie, `x-appwrite-session`, `X-Fallback-Cookies` | same |
| Realtime JWT | `x-appwrite-jwt`, `?jwt=` | same |
| Realtime admin mode | `mode=admin` / `x-appwrite-mode`, console session, **or standard project key** | `mode=admin` / `x-appwrite-mode`, console session |
| Realtime account key | not implemented | `x-appwrite-key` + `x-appwrite-user`, console only |
| Realtime impersonation | user ID header/query only | user ID, email and phone headers/queries |
| MQTT | MQTT 5 Authentication Method/Data only | MQTT 5 Authentication Method/Data only |
| MQTT project | `projectId` user property, default `console` | `projectId` user property, default console |
| MQTT 3.1.1 username/password | ignored; authentication impossible | ignored; authentication impossible |

---

## 2. Realtime wire contract

### 2.1 Handshake and frames

The reference and candidate agree on the outer envelopes:

```json
{"type":"connected","data":{"channels":["documents"],"subscriptions":["sub-id"],"user":{...}|null}}
{"type":"pong"}
{"type":"response","data":{"to":"subscribe","success":true,"subscriptions":[{"subscriptionId":"id","channels":["..."],"queries":["..."]}]}}
{"type":"response","data":{"to":"unsubscribe","success":true,"subscriptions":[{"subscriptionId":"id","removed":true}]}}
{"type":"response","data":{"to":"authentication","success":true,"user":{...}}}
{"type":"response","data":{"to":"presence","presence":{...}}}
{"type":"event","data":{"subscriptions":["id"],"channels":["..."],"events":["..."],"timestamp":"...","payload":{...}}}
{"type":"error","data":{"code":1003|1008|1013|401|403|404|412,"message":"..."}}
```

`subscriptions` is a JSON array when the slot indexes are contiguous from zero and a JSON object
when they are not; both implementations use the same PHP-array/`BTreeMap` rule. URL subscriptions
use `channels[]` plus per-channel filter slots such as `documents[0][]=<query>`. The reference
uses `$request->getQuery('channels')`; the candidate parses `channels[...]` itself.

### 2.2 Error frames and close codes

| Scenario | Candidate frame | Candidate close | Reference frame | Reference close |
|---|---|---|---|---|
| Unknown project | 1008 `Missing or unknown project ID` | 1008 | same | 1008 |
| Invalid URL channels (non-array) | 1008 `channels is not a valid array.` | 1008 | same | 1008 |
| Invalid URL query | 1003 `Invalid query: ...` | 1003 | 1008 policy wrap around the `QueryException` | 1008 |
| Bad session in `authentication` | 1003 `Session is not valid.` | stays open | same | stays open |
| Missing `session` key | 1003 `Session is not valid.` | stays open | 1003 `Payload is not valid. Session is required` | stays open |
| Unknown `type` | 1003 `Message format is not valid.` | stays open | 1003 `Message type is not valid.` | stays open |
| Guest subscribe under deny policy | 401 | stays open | 401 | stays open |
| Too many messages | 1013 + close 1013 | 1013 | 1013 + close 1013 | 1013 |
| Policy violation (1008) | 1008 | 1008 | 1008 | 1008 |
| Other connect error (401/403/404/412) | frame code is preserved | **1008** | frame code is preserved | **the application code** |

The candidate normalizes every connection-refusal close code below 1000 to 1008 in
`crates/fullboard/worker/src/realtime.rs:1272-1277`; the reference closes with the exception code
(`app/realtime.php:1212`). In-band unauthorized closes use 1008 in the candidate
(`realtime.rs:1280-1283`), while the reference uses the 401 exception code
(`app/realtime.php:1440-1446`).

### 2.3 Realtime event names and audiences

The candidate builds event names and channel families in
`crates/fullboard/worker/src/realtime/delivery.rs:465-660`. For the families it implements, the
shape matches the reference's `fromPayload()` for records, files, users, teams and presences:
action suffixes are added to leaf channels, wildcard event permutations are produced, and the
`account` channel is rewritten to `account.{userId}` (and, for guests, kept literal for the four
actions). The major missing piece is the family switch itself: `Outbox::project()` returns `None`
for everything except `users`, `teams`, `presence`, `file`, `row` and `document`
(`delivery.rs:144-163`), whereas the reference handles projects, schema, executions, deployments,
reports, videos, rules, migrations and monitors (`Messaging/Adapter/Realtime.php:1097-1319`).

---

## 3. MQTT wire contract

### 3.1 CONNECT / CONNACK

Candidate and reference both:

- accept protocol level 4 (3.1.1) and 5;
- require the `projectId` user property (default console);
- use enhanced authentication only: `Authentication Method` `appwrite-session` or
  `appwrite-jwt`, with `Authentication Data` carrying the encoded session/JWT;
- echo the Authentication Method in a successful or refused CONNACK;
- cap the negotiated keep-alive at 1,200 s and return Server Keep Alive when the client's value
  changes;
- refuse with reason `0x87` (not authorized) for an invalid credential, blocked user or failed
  session, and `0x97` (quota exceeded) for rate/connection limits;
- encode CONNACK as `20 <len> 00 <reason> <props>` for MQTT 5 and `20 02 00 <return-code>` for
  3.1.1, with 3.1.1 failures collapsed to return code 5.

The candidate additionally validates the protocol name (`MQTT`), reserved flags, will QoS/retain
consistency, the absence of trailing bytes, and the CONNECT property set. That is a strictness
improvement: the reference accepts CONNACK-only properties such as 0x28–0x2A in CONNECT, while the
candidate rejects them as MQTT 5 requires.

### 3.2 SUBSCRIBE / SUBACK, UNSUBSCRIBE / UNSUBACK

Both implementations resolve an exact filter to a topic document by ID (the reserved
`users/<userId>` form maps to `md5(filter)`), require the connection's user to be a topic
subscriber unless the filter is the user's own reserved topic, refuse wildcards with `0x80`,
grant `min(requested QoS, topic QoS, 1)` and replay offline QoS 1 before sending SUBACK. The
candidate emits a v5 reason code per filter and a v3 granted-QoS/0x80 byte; it emits a v3
UNSUBACK containing only the packet ID and a v5 reason list of zeros.

### 3.3 PUBLISH / PUBACK / AUTH / DISCONNECT

Outbound candidate PUBLISH is always header `0x30`, `0x32` or `0x3A` — i.e. QoS 0 or QoS 1 with
optional DUP — includes an empty MQTT 5 property block, and never sets retain. Inbound PUBLISH is
accepted structurally and discarded (`mqtt.rs:377-381`); there is no PUBACK for inbound QoS 1 and
no PUBREC/PUBREL/PUBCOMP. AUTH accepts only reason `0x19`, requires the same project and user,
returns `0xF0 0x00 <props>` with the Authentication Method, and refuses with `0x87`. DISCONNECT
from the client is accepted without parsing the reason/properties; server DISCONNECT is encoded
only for MQTT 5 (3.1.1 closes the socket).

### 3.4 Transport differences

| Aspect | Candidate | Reference |
|---|---|---|
| WebSocket path | `/v1/mqtt`, `/mqtt`, or `/` with subprotocol | Dedicated WS listener |
| WebSocket subprotocol | Required on fetch/DO; optional on TCP-upgrade path | Echoed if offered, not required |
| WebSocket frame type | Binary only | Swoole message payload treated as MQTT bytes |
| Raw TCP | `#[event(connect)]` | Swoole TCP listener |
| TLS | `[D]` edge/Spectrum | `[D]` edge/Swoole TLS adapter exists but is not wired in `app/mqtt.php` |
| Max packet | 64,000 default | 64,000 default |
| Max WS chunk | 128,000 | 64,000 |

### 3.5 MQTT error frames and close behavior

| Scenario | Candidate | Reference |
|---|---|---|
| CONNECT authentication/authorization failure | CONNACK `0x87` + reason string; socket closed | same |
| CONNECT rate/quota limit | CONNACK `0x97` + reason string; socket closed | same |
| Malformed CONNECT / bad flags / bad packet | `DISCONNECT 0x81` on MQTT 5, socket close on 3.1.1 | codec exception → socket close, no MQTT error packet |
| Unknown/unsupported packet type | `DISCONNECT 0x82` on MQTT 5, socket close on 3.1.1 | codec/adapter close |
| Inbound QoS 1 PUBLISH | no PUBACK; socket stays open (message discarded) | no PUBACK; socket stays open |
| Inbound QoS 2 PUBLISH | no PUBREC/PUBREL/PUBCOMP; socket stays open | no QoS 2 exchange |
| SUBSCRIBE rate limit | `DISCONNECT 0x96`, no SUBACK | `DISCONNECT 0x96`; the handler also marks every filter denied and the server attempts a SUBACK after the close |
| SUBSCRIBE filter count over limit | `DISCONNECT 0x97`, no SUBACK | `DISCONNECT 0x97`; same denied-SUBACK attempt |
| Session/credential revoked | `DISCONNECT 0x87`; close 1000 | `DISCONNECT 0x87`; adapter close |
| Keep-alive expired | socket close, no MQTT DISCONNECT | socket close, no MQTT DISCONNECT |
| Packet larger than client Maximum Packet Size | `DISCONNECT 0x95` | no equivalent check in `Connection::publish()` |
| WebSocket close code | always `1000` after any server DISCONNECT | Swoole `close()` default; no explicit code |

---

## 4. Findings

Severity is protocol/user impact, not exploitability alone. `[D]` items are deployment-dependent.

### 4.1 Realtime findings

| ID | Sev | Evidence (candidate → reference) | Scenario | Impact | Fix |
|---|---|---|---|---|---|
| RT-01 | High | `realtime.rs:618-624`, `:658-666` → `src/Appwrite/Realtime/Event/Handler.php:98-106` | A session is deleted, the user is blocked, or an admin membership loses access while the socket is subscribed. Reference delivers the event that ended access, then sends the 401 error and closes. Candidate recomputes `viewer()` first, gets `None`, and closes without sending the event. | The client never sees `users.U.sessions.X.delete`, `users.U.update.status` or the team/admin revocation event that the reference E2E suites assert. It only sees the 401 error frame. This is a real loss of a terminal event and breaks client state reconstruction. | Deliver the current outbox row to connections that were authorized at publish time, then send the error and close. Alternatively, keep the previous viewer/roles for one final delivery and mark the socket closing. |
| RT-02 | High | `realtime.rs:469-501`, `:548-572` → reference has no per-connection cursor; `Message/Handlers/Subscribe.php:144-197`, `Authentication.php:136-165` | (a) Client re-subscribes an existing `subscriptionId` to add/change channels while events are queued; (b) client sends `authentication` on a socket that already has subscriptions. Candidate sets `from = latest(...)` and rebuilds the subscription with it; authentication also sets `socket.after = from`. | Every event with `id` between the old cursor and `latest` is skipped for that subscription (and, for authentication, for all subscriptions). A re-subscribe used only to change a filter can silently drop a burst of database events. | Keep `current.from` when replacing an existing subscription. On same-user authentication keep `socket.after`; only a genuinely new subscription should start at `latest()`. Add a test that queues events, re-subscribes, and still receives them. |
| RT-03 | High | `realtime/delivery.rs:12` (`BATCH = 4`), `:28-39`; `realtime.rs:645-646`, `:688` | A project emits a burst larger than 4 events. Each `deliver()` reads at most 4 rows and schedules the next alarm 200 ms later when the batch is full. | Sustained backlog drain is about 20 events/s per project across all sockets. A busy project falls behind indefinitely; new sockets start at `latest()` and skip the backlog, so only long-lived clients see the growing delay. | Loop until `pending()` returns fewer than `BATCH`, or raise the batch and schedule an immediate follow-up (`Duration::ZERO`). Consider a per-project queue/pub-sub path for fan-out rather than polling D1 rows. |
| RT-04 | High | `realtime/delivery.rs:144-163` returns `None` for any audit family other than users/teams/presence/file/row/document → `Messaging/Adapter/Realtime.php:1097-1319` | A console/admin socket subscribes to `projects.{id}`, `executions`, `functions.{id}`, `sites...`, `reports...`, `videos...`, `rules`, `migrations` or `monitors`; database schema events (`attributes`, `columns`, `indexes`) are published under the database family. | The socket connects successfully but is silent for those families. Console live build/deployment/execution views and project-level invalidation events cannot work through realtime. | Implement the missing projections and channels, or reject those channels explicitly at subscribe/connect with a documented error so clients do not wait forever. |
| RT-05 | High | `realtime/protocol.rs:96-98` rejects every `console.tail` / `console.tail.*` channel → `Message/Handlers/Subscribe.php:88-142`, `EventTailRegistry` | A console connection subscribes to `console.tail.{projectId}` (message or URL form). | The reference authorizes the tail against the target project's read roles, streams compact metadata at a token-bucket rate, and revokes it on membership/project/role changes. The candidate returns 1008 for every tail, including on `project=console`. This is known to be unimplemented (the candidate proof explicitly leaves it out). | Implement the tail registry and authorization, or mark the feature unsupported in the console/SDK and keep the 1008. |
| RT-06 | High | `realtime.rs:982-1009` (standard key accepted in admin mode), `:701-713` (key viewer gets `project.read_roles()`), `:148-160` → reference has no standard-key branch in `app/init/realtime/connection.php:286-315` | A project standard API key with any of the `admin_read_scope` values (`documents.read`, `files.read`, `users.read`, `teams.read`, …) opens `/v1/realtime?mode=admin` and subscribes to data channels. | The key's scopes are not used to constrain the realtime viewer. A key limited to `files.read` can receive document/row events whose live/read ACL includes `any` or any project read role. That is broader than the key's REST authority and broader than the reference's realtime credential surface. | Either reject standard keys in admin mode (reference behavior) or derive per-channel roles from the key's scopes and enforce them in `Event::payload`. Do not grant all project read roles from any one read scope. |
| RT-07 | Medium | `realtime/delivery.rs:176-196`; snapshot version from `platform_realtime_acl.resource_version` vs live `current_record` / `current_file` | A create or update event is published, then the record/file is deleted or recreated before the next 200 ms delivery batch. `acl.resource_version` is absent or different; the row is dropped. | The reference delivers every committed event. Candidate silently drops the create/update (and any event for a removed parent collection/bucket) even though a client saw the earlier state. Clients that missed the delete event can keep a stale row. | Use the outbox ACL snapshot as the delivery decision; use the live ACL only as a revocation check (send the event with snapshot roles, then close). Keep the version check only for rejecting a stale delete on a recreated resource. |
| RT-08 | Medium | `realtime/protocol.rs:73-80`; `realtime.rs:466-468`, `:477-478`, `:503-505` → `Message/Handlers/Subscribe.php:159-186` | The 101st connection subscription, a connection total above 100 channels/queries, or a single subscription above 100 channels. | Candidate emits one generic `Connection subscription, channel or query limit exceeded.` for every case. Reference emits distinct messages: `Connection must have at most N subscriptions...`, `...channels across its subscriptions...`, `...queries...`, `Subscription "id" must have at most N channels.` SDKs and the reference E2E suite assert the specific strings. | Return the specific error for each limit branch; only use the generic message for a genuinely combined failure. |
| RT-09 | Medium | `realtime/protocol.rs:132-139`, `:202-205` → `app/realtime.php:1023-1034` | URL `channels[0][0]=documents` (nested) or `channels[foo]=documents`. Candidate only accepts `channels[...]` whose bracket content parses as an optional integer; it silently ignores both forms. For the nested form the reference returns `1008 channels must contain only strings.`; for the string-key form PHP still yields the string value and accepts the channel. | Invalid client input is accepted as an empty subscription instead of being rejected, or a channel the reference would accept is dropped. The client believes it is subscribed either way. | Parse every `channels[...]` value as a string (PHP array semantics); reject nested arrays with the reference message. Do not require an integer index. |
| RT-10 | Medium | `realtime.rs:361-386` — no connection-attempt limiter → `app/realtime.php:958-969` (128/min/IP when `_APP_OPTIONS_ABUSE=enabled`) | An attacker opens/closes sockets rapidly from one address, or cycles guest connections. | Connection setup is expensive (D1 project/session/key lookups) and only the open-connection caps apply. The reference has a separate 128/min/IP abuse bucket when abuse is enabled. | Add a per-IP/project attempt bucket before creating the socket (D1 table or DO storage), matching the reference's 128/60 s. |
| RT-11 | Medium | `realtime.rs:30` (`FRAME_BYTES = 512_000`), `:291` (`>= 120`), `:300` → `app/realtime.php:353` (64,000), `:1253-1270` and `constants.php:51-53` (32/min when abuse is enabled) | A client sends a 512 KB frame or 33–120 messages in a minute. | The candidate accepts 8× the reference frame size and 3.75× the (abuse-enabled) message rate; it also enforces its 120-message limit when `_APP_OPTIONS_ABUSE=disabled`, where the reference enforces none. The candidate proof pins both with abuse disabled, so this is intentional until proven otherwise. Cost: memory/CPU per socket, larger D1/session work, and a weaker abuse bound than the reference. | Make both configurable (`_APP_REALTIME_MAX_FRAME_BYTES`, `_APP_LIMIT_REALTIME_MESSAGES`) and decide whether the deployment wants parity. If not, record the product decision in the operational docs. |
| RT-12 | Medium | `realtime.rs:1272-1283` → `app/realtime.php:1212`, `:1440-1446` | JWT invalid (401), blocked user (403), admin project not found (404), password reset required (412), or a session deleted while connected. | Candidate preserves the application code in the error frame but always closes with 1008 for connection refusals and in-band unauthorized closes; the reference closes with the application code. Exact close-code conformance fails, even though the error frame matches. | Either align with the reference or document the normalization. Do not change the error frame code; clients read that first. |
| RT-13 | Medium | `realtime.rs:1153-1164` (`user_error` returns 403/401/412), `:847-851`; reference `app/init/realtime/connection.php:317-320` | A blocked session opens a socket. Reference deliberately downgrades a blocked user to a guest (`user:null`); candidate refuses with 403 and closes. A session owing an MFA factor similarly connects as guest in the reference (candidate proof deliberately refuses with 401). | The reference E2E `testBlockedUserConnectsAsGuest` fails; clients cannot connect as guest to a project that allows guests when their session is stale. The candidate proof documents the factor-refusal as candidate-only; blocked-user behavior is not documented. | Decide product policy. For parity, treat blocked/pending-factor sessions as guests at connect and let the guest policy/subscription checks decide. Otherwise update the reference-derived tests and docs. |
| RT-14 | Low | `realtime/delivery.rs:109-124` → `src/Appwrite/Event/Realtime.php:64-90` | A project hides membership name/email/phone; the target member is subscribed to `memberships.{id}`. | Candidate masks only when `socket.user() != target`, so the target receives its own unmasked fields. Reference applies the privacy policy to the single payload for every member, with no self exemption. Payloads for the same event differ per viewer only in the candidate. | Mask for every receiver (or explicitly document a self exemption). Keep the payload one shape per event. |
| RT-15 | Medium | `realtime.rs:1139-1146` → `app/init/realtime/connection.php:404-406` | Console uses `x-appwrite-impersonate-user-email` or `x-appwrite-impersonate-user-phone` (or the query fallbacks). | Candidate ignores both; the socket is opened as the caller/admin instead of the target. For an admin-mode socket this can show the wrong user's profile/audience and makes the impersonation request a no-op. | Parse and resolve the email/phone target using the same project/console DB choice as the ID path; reject ambiguous combinations. |
| RT-16 | Medium | `realtime.rs:303-305`, `:463-465`, `:532-535`, `:591` → `Message/Dispatcher.php:48-50`, `Message/Handlers/Authentication.php:101`, E2E `RealtimeCustomClientTest::testManualAuthentication` | Unknown frame type, missing `session`, invalid JWT, malformed subscribe payload. | Exact error text differs: `Message format is not valid.` vs `Message type is not valid.`; `Session is not valid.` vs `Payload is not valid. Session is required`; generic `Payload is not valid.` vs specific field errors. The candidate proof pins some as candidate-only. | Centralize the reference messages for malformed known frames; keep generic text only for genuinely unparseable JSON. |
| RT-17 | Low | `realtime.rs:673-674` uses the outbox `created_at` verbatim → `Messaging/Adapter/Realtime.php:658` uses `DateTime::formatTz(DateTime::now())` | Any event frame. | The candidate emits `...Z` with millisecond precision; the reference emits an offset form such as `...+00:00`. Both are ISO 8601 but not byte-identical. | Format through the same UTC/offset helper used by REST responses, or document the canonical form. |
| RT-18 | Low | `realtime.rs:1230-1237` maps an absent/unparseable client IP to a shared `loopback` bucket → `Messaging/Adapter/Realtime.php:489-504` returns an empty owner (uncounted) | Requests without `CF-Connecting-IP`, or malformed values, from multiple clients. | All such clients share one 128-connection guest bucket in the candidate; the reference leaves them uncounted. This is stricter and can cause spurious `1008 Too many open connections`. | Use the edge's trustworthy header; if absent, do not count against a shared bucket (or derive a per-request key). |
| RT-19 | Low | `realtime.rs:1197-1227` validates `Origin` only → `app/init/realtime/connection.php:151-153` uses `Origin`, then `Referer` | A non-browser client sends `Referer` but no `Origin`. | The candidate skips origin validation entirely; the reference uses the Referer hostname for the platform/rule check. Browser WebSockets always send Origin, so the practical risk is limited, but it is a policy gap. | Mirror the reference's Origin-then-Referer host selection. |
| RT-20 | Low | `realtime/protocol.rs:87-94` restricts channels to ASCII `[A-Za-z0-9._\-:*]`, max 512 bytes → `Messaging/Adapter/Realtime.php:821-854` accepts any string | A custom channel containing `/`, `$`, a space/Unicode character, or a very long name. | The candidate rejects a channel the reference would accept. Appwrite-defined channels pass, but custom integrations can break at the handshake/subscribe. | Either document the channel grammar or relax it to the reference's string validation; keep the 512-byte cap only as a separate abuse limit. |
| RT-21 | Low | `realtime.rs:646`, `:688` (alarm every 15 s) → reference checks expiry on every send and every message (`Event/Handler.php:653-666`, `app/realtime.php:1352-1361`) | A session/JWT expires while a connection is idle or subscribed to a quiet channel. | Candidate detects expiry at the next alarm or delivery, up to 15 s later; a message before then is checked, so the window is bounded. Reference checks on every message/send, so expiry is immediate at the next interaction. | Acceptable polling trade-off; document it. If exact behavior matters, check expiry in `websocket_message` before dispatch (the candidate already checks the viewer, but only when a message arrives). |
| RT-22 | Medium | `realtime/protocol.rs:301-318` (`compare()` returns `None` for mixed JSON types) → `src/Appwrite/Utopia/Database/RuntimeQuery.php:249-279` (PHP's `<`, `<=`, `>`, `>=` coerce numeric strings and numbers) | A client filters a numeric-looking string attribute (`"10"`) with `greaterThan(9)`, or a numeric attribute with a numeric string (`"9"`), or compares a boolean/number mix. Candidate treats the pair as incomparable and does not match; reference's PHP comparison returns true for the numeric pair. | Query-filtered subscriptions can miss events the reference delivers. `equal`/`notEqual` are strict in both, so the gap is limited to ordering comparisons and mixed scalar types. | Implement PHP-compatible scalar coercion for ordering comparisons (numeric strings, int/float, bool) or reject mixed-type queries explicitly; add a matrix test using string and numeric attributes. |
| RT-23 | Low | `realtime.rs:672-685` sends the event before `ws.serialize_attachment(&socket)` advances `socket.after` | The DO isolate is evicted or fails between `ws.send` and the attachment write. | The next delivery run sees the old `after` and re-sends the same outbox row. The event frame has no event ID, so a client cannot deduplicate. The reference has no replay, so this is candidate-only at-least-once behavior. | Accept at-least-once and document it, or include the outbox ID in the event frame (additive field) so SDKs can dedupe. Persisting `after` before sending would convert the duplicate to a loss and is worse. |
| RT-24 | Medium | `realtime.rs:387-390` → `Error::invalid` (1003) for a bad URL query; `app/realtime.php:1103-1113` catches `QueryException` and throws `REALTIME_POLICY_VIOLATION` (1008) | URL subscription with an unsupported query method, invalid select, empty logical query, or over-limit nesting. | Candidate sends error code 1003 and closes 1003; reference sends 1008 and closes 1008. The candidate proof pins 1003 as candidate-only, but the exact error frame and close code still differ from the reference. | Decide the URL-query error class. For parity, map URL `Query::parse` failures to 1008 `Invalid query: ...`; keep in-band `subscribe` query errors at 1003 (reference's Subscribe handler uses `REALTIME_MESSAGE_FORMAT_INVALID`). |
| RT-25 | Low | Candidate has no `x-appwrite-user` handling; `app/init/realtime/connection.php:286-315` implements console account API keys | A console client connects with `x-appwrite-key` + `x-appwrite-user` (account key) instead of a console session. | The reference authenticates the console account; the candidate ignores the account key and either refuses or treats the connection as a guest/standard-key admin connection depending on `mode`. | Implement the console-only account-key path, or reject it explicitly with a documented error rather than silently falling through. |

### 4.2 MQTT findings

| ID | Sev | Evidence (candidate → reference) | Scenario | Impact | Fix |
|---|---|---|---|---|---|
| MQ-01 | High | `mqtt/packet.rs:176` only parses auth properties for v5; `mqtt.rs:409` rejects an empty identity → `packages/mqtt/src/Packet/Connect.php:35-41`, `src/Appwrite/Mqtt/Handler.php:69` | A stock MQTT 3.1.1 client connects with username/password (the normal 3.1.1 auth mechanism). | The candidate parses level 4 but never reads username/password, so `Identity::authenticate` receives empty method/data, returns `None`, and replies CONNACK 5 (not authorized) for every 3.1.1 client. The reference has the same limitation, so MQTT 3.1.1 support is nominal in both. | Either implement username/password (project + credential, or Appwrite session) for level 4, or reject level 4 explicitly with a documented CONNACK 5 and stop advertising 3.1.1 support. |
| MQ-02 | High | `mqtt.rs:377-381` validates then discards inbound PUBLISH; `mqtt/packet.rs:300-315`; reference `src/Appwrite/Mqtt/Handler.php:421-429` also no-ops | A standard MQTT client PUBLISHes at QoS 1 or 2. | Candidate sends no PUBACK (QoS 1) and no PUBREC/PUBREL/PUBCOMP (QoS 2), and does not route the message to subscribers. A QoS 1 publisher retransmits forever or disconnects; a QoS 2 publisher stalls. The reference is also push-only, but its `onPublish()` no-op has the same wire consequence. | For a push-only broker, explicitly close inbound PUBLISH with a documented DISCONNECT/reason (or return PUBACK with an unsupported error) rather than silently accepting it. If publish is in scope, implement the full QoS handshake and fan-out. |

| MQ-04 | Medium | `mqtt/packet.rs:418-429` always emits QoS 0/1; no PUBREC/PUBREL/PUBCOMP cases in `mqtt.rs:285-384` → reference `packages/mqtt/src/Packet.php` also lacks 5/6/7. | A client requests QoS 2, or a legacy/manual publication row carries QoS 2. | The candidate never encodes a QoS 2 publish: it grants at most 1 and degrades any computed QoS 2 to a QoS 1 header, without the QoS 2 handshake. Inbound QoS 2 PUBLISH also gets no PUBREC. Reference can encode a QoS 2 header but still lacks PUBREC/PUBREL/PUBCOMP. | Enforce a maximum QoS of 1 in the topic catalog and CONNACK (`Maximum QoS = 1`); reject or downgrade QoS 2 deterministically. Implement the QoS 2 handshake only if the product needs it. |
| MQ-05 | Medium | `mqtt.rs:387-444` parses will flags/data but never stores them; `packet.rs:418-429` never sets retain → reference `Connect.php:46-53` parses will but `Handler.php` never uses it; `V5::publish()` has no retain parameter | A client sets a Will, or publishes with retain. | Will is never published on abnormal disconnect, and retained messages are neither stored nor delivered on subscribe. Both implementations share this gap, but it is visible MQTT protocol behavior. | Implement will storage/publication and retained-message storage, or state clearly that the broker is non-retained/no-will and reject those flags. |
| MQ-06 | Medium | `mqtt/auth.rs:94-119` only counts connections; no client-id takeover | Two clients connect with the same Client Identifier. | MQTT 3.1.1/5 require the server to disconnect the existing client and attach the session to the new one. Candidate keeps both sockets live, so both receive the same topic and share/advance the same cursor; a reconnect can race the old socket. Reference also lacks takeover. | Track client IDs per project and disconnect the previous connection on CONNECT; decide whether to transfer the replay cursor. |
| MQ-07 | Medium | `mqtt/packet.rs:126-128` parses `Session Expiry Interval` (0x11) and discards it; `mqtt/subscriptions.rs:126` uses a fixed 7-day cursor TTL | A client requests a short or zero session expiry, or relies on the default. | Cursors persist for 7 days regardless of the requested session expiry. A client that expects its session to expire after 60 s can still be replayed days later; a client that requests a long expiry is capped by the 7-day ledger retention. | Store the session expiry with the cursor (or in the connection row) and apply it when loading/purging; use `cleanStart` and expiry consistently. |
| MQ-08 | Medium | `mqtt.rs:248-263` checks `identity.active` only every 30 s for idle sockets; `subscriptions.rs:264-268` checks every alarm (3 s) only when filters exist → reference `src/Appwrite/Mqtt/Event/Handler.php:65-111` revokes from a pub/sub event | A session is deleted/blocked or a user is removed while an MQTT connection is open. | Subscribed sockets are disconnected within ~3 s; a connection with no filters can linger up to ~30 s, plus alarm scheduling. The reference consumes explicit revoke events and expires even idle connections. There is no equivalent of `_APP_MQTT_SESSION_RECHECK` event handling. | Consume the account/session revoke event in the broker (or pulse the MQTT DO) and check the identity on every alarm for all sockets, not only those with filters. |
| MQ-09 | Medium | `mqtt.rs:27` (`CHECK_INTERVAL = 3 s`), `:190-218` — broker polls D1 publications on its alarm; no pulse from `messaging/dispatch` → reference `app/mqtt.php:177-251` subscribes to the `mqtt` pub/sub channel | A campaign is published while an MQTT client is subscribed. | Live delivery is polled every 3 s, so P50/P99 latency is up to 3 s (plus dispatch/ledger time); the reference fans out from pub/sub immediately. QoS 0 freshness is noticeably worse; QoS 1 still replays correctly. | Pulse the MQTT shard when a publication is recorded (e.g. a DO fetch like `realtime::pulse`) or subscribe to a queue/stream instead of polling. |
| MQ-10 | Medium | `mqtt.rs:67-77` requires `mqtt` in `Sec-WebSocket-Protocol` on the fetch path; `mqtt/tcp/websocket.rs:40-52` accepts an absent header → reference `packages/mqtt/src/Adapter/Swoole.php:112-128` echoes `mqtt` only if offered | A client opens a WebSocket without the `mqtt` subprotocol. | The same client works on the raw-TCP WebSocket path but gets HTTP 426 on `/v1/mqtt`. The reference accepts both. This creates a transport-dependent client configuration. | Make both paths apply the same rule. Prefer requiring `mqtt` (correct for MQTT-over-WebSocket) and document it; or accept and echo on both. |
| MQ-11 | Medium | `mqtt/packet.rs:286-298` accepts PUBACK reason codes; `mqtt/subscriptions.rs:390-404` ignores the reason and advances the cursor | A client PUBACKs with a failure reason (`0x80`, `0x83`, `0x87`, `0x90`, `0x91`, `0x97`, `0x99`). | The message is treated as delivered and the cursor can advance past it, so it is never retried; the reference also ignores the reason. For QoS 1 reliability this turns a negative acknowledgement into a permanent loss. | Parse the reason; on a failure reason keep the pending entry/retry, or at least do not advance the cursor past an unaccepted message. |
| MQ-12 | Low | `mqtt/subscriptions.rs:296-300` drops a filter when `topic.generation` changes (non-reserved topic) | A topic is deleted and recreated while a client stays subscribed. | The client's subscription silently disappears; it receives no UNSUBACK/DISCONNECT and must re-subscribe. The reference's in-memory store is keyed by the wire topic and keeps the subscription unless an explicit unsubscribe event removes it. | Notify the client (DISCONNECT reason or an application-level control message) or keep the subscription and re-resolve the new generation, as the reserved-user branch already does. |
| MQ-13 | Low | `mqtt/packet.rs:13-20` reports an oversize packet as `Err`; `mqtt.rs:160` maps it to `0x81` (malformed packet) instead of `0x95` (packet too large) | A client sends a valid packet header whose remaining length exceeds the 64 KB cap. | The reason code is wrong; MQTT 5 clients cannot distinguish a malformed frame from a size limit. | Return `0x95` when the declared remaining length exceeds the maximum, and reserve `0x81` for malformed variable-length headers. |
| MQ-14 | Low | `mqtt/packet.rs:342-369` CONNACK properties contain only auth method, server keep-alive and reason string → reference `Connack.php`/`Handler.php` also omits capability properties | A client negotiates features using CONNACK. | The broker does not advertise `Maximum QoS` (effectively 1), `Retain Available` (no), `Wildcard Subscription Available` (no), `Shared Subscription Available` (no) or `Subscription Identifier Available` (no). Clients assume MQTT defaults, then their QoS 2/retain/wildcard/shared attempts fail or are ignored. | Add a capability property block to every successful CONNACK. This is a small wire change with large interoperability value. |
| MQ-15 | Low | `mqtt/packet.rs:172-190` never rejects a Password flag without a User Name flag | A malformed CONNECT sets only 0x40. | Candidate accepts it (password parsed, username empty), while MQTT requires a protocol error. Reference is equally permissive. | Reject `(flags & 0x40) != 0 && (flags & 0x80) == 0` with CONNACK 0x81/DISCONNECT 0x81. |
| MQ-16 | Low | `mqtt.rs:288-304` re-authenticates with any supported method and only checks same project/user → reference `Handler::onAuthenticate` also checks only user | A client re-authenticates with a different method than it used at CONNECT. | The identity is replaced with the new method's credential; `identity.method` changes, but no privilege change occurs because the user must match. Still diverges from the expectation that re-auth uses the same mechanism. | Require `incoming.method == identity.method` (or the documented allowed transition) and reject otherwise with 0x87. |
| MQ-17 | Low | `mqtt.rs:285-384` has no PUBLISH/PING rate limit; only CONNECT (`:420`) and SUBSCRIBE (`:309`) consume `platform_mqtt_rates` | A client floods QoS 0 PUBLISH or PINGREQ packets. | Each packet is parsed and (for PUBLISH) validated, consuming CPU/DB session work on the DO/TCP path without a per-user budget. The reference also does not rate-limit these packets. | Add a per-user packet budget or close on excessive PUBLISH; at minimum count PINGREQ and PUBLISH toward the existing bucket. |
| MQ-18 | Low | `mqtt.rs:28` (`CONNECT_GRACE_MS = 45_000`) → reference `Server.php:29` (`CONNECT_GRACE = 30`) | A client opens a socket and never sends CONNECT. | The candidate holds the socket and DO/connection slot for 45 s instead of 30 s; with connection limits this is a small resource-exhaustion difference. | Align to 30 s or make it configurable. |
| MQ-19 | Low | `mqtt/auth.rs:109-116` deletes the cursor in the CONNECT batch when `clean` is true → reference `src/Appwrite/Mqtt/Handler.php:844-847` purges inside `replayBacklog()` when a subscription is actually granted | A client reconnects with `cleanStart=true`, does not send SUBSCRIBE (or fails before it), then disconnects; another client later resumes with the same Client Identifier and `cleanStart=false`. | The previous persistent cursor is erased at CONNECT even though no new clean session was established, so the later client loses its offline replay window. Reference keeps the cursor until the clean session subscribes. | Purge only when the clean session's first granted SUBSCRIBE succeeds (or when CONNECT is followed by a successful subscription), not in the CONNECT admission batch. |

`MQ-03` is intentionally absent: the CONNECT-property concern was withdrawn after checking the
MQTT 5 property applicability. The candidate accepts exactly the CONNECT set; see §6.

### 4.3 Cross-cutting and deployment findings

| ID | Sev | Evidence | Impact | Fix / note |
|---|---|---|---|---|
| D-1 | Medium | `realtime.rs:31` (`PROJECT_CONNECTIONS = 2_048`), `:384`, `:1240-1253`; reference `constants.php:51-53` | Reference limits 32 user / 128 guest connections **per worker**, so a multi-worker deployment permits more per project. Candidate limits per project Durable Object, which is stricter and easier to reason about, but capacity/behavior under many workers differs. | Document the per-DO limit and size `PROJECT_CONNECTIONS` for the hottest project. |
| D-2 | High (deployment) | `crates/fullboard/worker/src/lib.rs:66-68`, `mqtt/tcp.rs:19-35`; `docs/deployment.md:67` (F21) | MQTT raw TCP (`1883`/TLS `8883`) has no production ingress in `wrangler.toml`; it needs Spectrum or an equivalent TCP route. Only MQTT-over-WebSocket is reachable on the normal fetch path. | Provision Spectrum/TLS or document MQTT-over-WebSocket as the only supported transport. |
| D-3 | Medium | Candidate `/v1/mqtt`, `/mqtt`, `/` + subprotocol; reference `app/mqtt.php:160-167` defaults to TCP 1883 and WS 8083, E2E TLS WS on 8084 | Clients configured for the reference's ports/paths need a different URL and subprotocol behavior. | Publish the canonical endpoint for the Cloudflare deployment. |
| D-4 | Medium | `realtime.rs:1230-1237` trusts `CF-Connecting-IP`; reference `Request::getIP()` | Guest limits and abuse keys depend on the edge header. A direct/origin bypass or a different proxy header changes the bucket. | Ensure the Worker is only reachable through the edge and normalize IPv4-mapped IPv6 (the reference already does). |
| D-5 | Low | Candidate has no project-region check; reference `app/realtime.php:883-887` rejects a project outside `_APP_REGION` | In a multi-region deployment, a socket can be served from a region that does not own the project. | Add the region check or document single-region Durable Objects. |
| D-6 | Low | `_APP_OPTIONS_ABUSE` disables MQTT connect/subscribe limits (`mqtt/auth.rs:75-78`); reference also gates TimeLimit on the same env | Turning abuse off removes the only MQTT rate limiting (MQ-17) and the realtime message/connection abuse paths. | Keep the reference's operational warning: disabled abuse is unsafe in production. |
| D-7 | Medium | `realtime.rs:259` serializes every DO fetch/delivery with a mutex; reference uses multiple Swoole workers with per-worker state and pub/sub | A single hot project's realtime throughput is bounded by one DO, one alarm and the 4-row batch (RT-03). | Capacity-plan hot projects; consider sharding or a queue-based fan-out. |

---

## 5. Top 20 protocol risks

Ordered by expected user-visible impact, not by table order.

1. **RT-01 — revoke-before-delivery.** Clients lose the event that ended their access (session
   deleted, user blocked, admin membership/team removed). Reference delivers then closes.
2. **RT-02 — cursor reset on re-subscribe/re-auth.** Existing subscriptions silently skip every
   event between their old cursor and `latest`.
3. **RT-06 — standard API key in admin mode gets all project read roles.** A key's scopes do not
   bound the realtime viewer.
4. **RT-04 — missing console/schema event families.** Admin/console subscriptions connect but
   never receive projects, executions, deployments, schema, reports, videos, rules, migrations or
   monitors.
5. **RT-05 — `console.tail` is always refused.** Authorized console live tail, its rate limit and
   its revocation semantics are absent.
6. **RT-03 — realtime backlog drain ~20 events/s/project.** Bursts outrun the 4-row/200 ms loop;
   new clients skip the backlog.
7. **MQ-01 — MQTT 3.1.1 cannot authenticate.** Level 4 is parsed but username/password is ignored;
   every 3.1.1 client receives CONNACK 5.
8. **MQ-02 — inbound MQTT PUBLISH is accepted and discarded.** No PUBACK/PUBREC/routing; standard
   publishers retry or stall.
9. **RT-22 — mixed-type ordering queries miss events.** PHP's loose ordering comparison and the
   candidate's strict JSON type comparison disagree for numeric strings and mixed scalars.
10. **MQ-08 — MQTT revocation is polled, not event-driven.** Idle connections can outlive a
    deleted session by up to ~30 s; subscribed ones by ~3 s.
11. **MQ-09 — MQTT live delivery is a 3 s poll.** The reference pushes from pub/sub immediately.
12. **RT-07 — stale record events are dropped on delete/recreate.** A create/update can disappear
    before delivery, unlike the reference's per-event stream.
13. **RT-08 — one generic realtime limit error.** Clients cannot tell subscription vs channel vs
    query vs per-subscription limits; reference E2E asserts the specific messages.
14. **RT-09 — malformed/nested URL channels are silently ignored.** A client can connect with an
    empty subscription instead of getting `1008 channels must contain only strings.`
15. **RT-10 — no realtime connection-attempt rate limit.** The reference's 128/min/IP bucket is
    missing; connection setup is the expensive part.
16. **RT-11 — 512 KB frames and 120 messages/min.** 8× and 3.75× the reference limits; the proof
    pins both, so this must be an explicit product decision.
17. **RT-12 — close codes are normalized to 1008 for app errors.** The error frame code is right;
    the WebSocket close code is not the reference's application code.
18. **RT-13 — blocked/pending-factor sessions are refused instead of downgraded to guest.** The
    reference's blocked-user E2E behavior is not reproduced.
19. **MQ-04 — QoS 2 is not implemented.** The broker grants at most QoS 1, never encodes a QoS 2
    publish, and has no PUBREC/PUBREL/PUBCOMP exchange.
20. **MQ-05/MQ-06/MQ-07 — MQTT session semantics are incomplete.** No will, no retained messages,
    no client-id takeover, and `Session Expiry Interval` is ignored.

Also material, but outside the top 20: `RT-14` (membership privacy self exemption), `RT-15`
(impersonation by email/phone), `RT-16` (error text), `RT-17` (timestamp form), `RT-18` (guest IP
fallback), `RT-19` (Referer origin), `RT-20` (channel grammar), `RT-21` (15 s expiry polling),
`RT-22` (mixed-type ordering comparisons), `RT-23` (send-before-cursor duplicate window),
`RT-24` (URL-query error code 1003 vs 1008), `RT-25` (console account key),
`MQ-10` (WS subprotocol inconsistency), `MQ-11`
(negative PUBACK ignored), `MQ-12` (topic recreation drops an active filter), `MQ-13` (oversize
reason code), `MQ-14` (missing capability advertisement), `MQ-15` (password without username),
`MQ-16` (AUTH method change), `MQ-17` (no PUBLISH/PING budget), `MQ-18` (45 s CONNECT grace),
`MQ-19` (clean-start cursor purge timing).

---

## 6. No issue found

The following were checked and found consistent with the reference, or the difference is a
documented deployment choice rather than a protocol defect.

### Realtime

- **Envelope and handshake.** `connected`, `pong`, `response` (subscribe/unsubscribe/
  authentication/presence), `event` and `error` objects have the same field names and nesting as
  the reference. Subscription IDs are returned as a JSON array for contiguous URL slots and an
  object otherwise, matching PHP's array encoding.
- **Ping/pong.** `{"type":"ping"}` returns exactly `{"type":"pong"}` with no `data` key; both
  implementations route it through the same dispatcher (the candidate's extra `settings`/`viewer`
  work is a performance issue, not a wire difference).
- **Default channel/query limits.** 100 subscriptions, 100 channels and 100 queries match the
  reference defaults; the per-`subscribe` batch cap is 100; the per-query value cap is 100; a
  query string over 4,096 bytes is rejected.
- **Query semantics for the supported operators.** `equal`, `notEqual`, `lessThan`,
  `lessThanEqual`, `greaterThan`, `greaterThanEqual`, `isNull`, `isNotNull`, `and`, `or` and
  `select("*")` match the reference's `RuntimeQuery::ALLOWED_QUERIES` and AND-within/OR-across
  subscription logic. Select is the only allowed projection and must be exactly `"*"`. The
  exception is mixed-type ordering coercion (`RT-22`).
- **Subscription merge/replace.** Reusing a `subscriptionId` adds channels and replaces queries;
  an empty channel list on an existing ID keeps the old channels; an empty query list becomes
  select-all; a subscription with no channels is not stored. Batch validation happens before
  mutation (unsubscribe validates every ID first; subscribe keeps the old state when a later
  payload fails). The candidate's cursor reset is the exception (`RT-02`), not the merge rules.
- **Channel normalization.** `account` becomes `account.{userId}`; `account.{action}` becomes
  `account.{userId}.{action}` for a signed-in user and stays literal for a guest; other
  `account.*` names are dropped, matching `Realtime::convertChannels()`.
- **Presence.** `status` is required, `presenceId` accepts `unique()`, metadata accepts an object
  (empty array is treated as an empty object), permissions are validated and the response omits
  internal fields. The close/re-auth release path is backed by the
  `platform_presence_release`/`platform_presence_deleted` triggers, so the row is deleted and the
  `presences.{id}.delete` outbox event is emitted when the last hold goes away.
- **Guest policy.** A URL subscription by a guest is refused at the handshake with 1008; an
  in-band `subscribe` is refused with 401 while the socket stays open so the client can
  authenticate; a signed-in connection bypasses the policy. This matches the reference E2E
  `testDenyRealtimeGuestsPolicy`.
- **Connection limits.** 32 authenticated connections and 128 guest connections are enforced and
  a closed socket frees its slot; the project-wide 2,048 cap is an additional safety net.
- **Admin membership derivation.** Admin-mode roles drop `project-{otherProject}-` roles and keep
  team-wide/project-scoped roles, and the admin read check yields 401 for a stranger and 404 for
  a member of another project, matching `testAdminModeRequiresProjectAccess`.
- **Project isolation.** The Realtime DO is named by project ID; `Socket.project` is checked in
  delivery; MQTT topic/auth queries bind `project_id` and `user_id`. No cross-project channel
  match was found.

### MQTT

- **Packet framing.** Remaining-length parsing is canonical (rejects overlong encodings and
  >4-byte lengths), packet boundaries are buffered across TCP reads and WebSocket messages, and
  a partial final packet is retained (encrypted in DO storage on the WebSocket path).
- **CONNECT/CONNACK for MQTT 5.** The project user property, Authentication Method/Data,
  Authentication Method echo, Server Keep Alive property and refusal reason strings match the
  reference shape. A 3.1.1 failure is encoded as return code 5.
- **CONNECT property applicability.** The candidate accepts exactly the MQTT 5 CONNECT set
  (`0x11`, `0x15`, `0x16`, `0x17`, `0x19`, `0x21`, `0x22`, `0x26`, `0x27`) and rejects
  CONNACK-only properties (`0x12`, `0x13`, `0x1A`, `0x1C`, `0x24`, `0x25`, `0x28`–`0x2A`). The
  reference's generic property parser accepts the latter in CONNECT; the candidate is the
  spec-correct side of that difference.
- **Keep-alive.** A client value of 0 becomes 1,200 s; a v5 value above 1,200 is capped and
  advertised through Server Keep Alive; v3.1.1 keeps the client's value. The 1.5× reap
  multiplier matches the reference E2E (`testKeepAliveReapsSilentClient`,
  `testKeepAlivePingKeepsClientAlive`).
- **SUBACK/QoS.** Wildcards and topics the user is not subscribed to are denied with `0x80`;
  granted QoS is `min(requested, topic.qos, 1)`; v3 SUBACK uses granted-QoS bytes and `0x80`;
  v5 SUBACK uses reason codes; v3 UNSUBACK is the packet ID only.
- **Replay.** The cursor is keyed by project/user/client/topic, bound to the topic generation,
  7-day retention, 5-message depth, prefix expiry cut (topic or minimum provider expiry), DUP
  flag on replay, oldest-first order, clean-start cursor replacement (timing caveat in `MQ-19`),
  provider expiry 0 = no replay, and non-contiguous PUBACK handling (only contiguous acks advance
  the cursor). This matches the
  reference E2E `testNonContiguousAckDoesNotDropMessages`, `testReplayIsBoundedByMaxDepth`,
  `testCleanStartDiscardsSession` and `testRecreatedTopicDoesNotReplayDeletedTopicMessages`.
- **Topic authorization.** A topic is resolved by ID, the reserved `users/{userId}` namespace
  maps to `md5(wire)` and is owner-only, ordinary filters require a subscriber row, and the
  broker rechecks the topic generation before delivering.
- **Transport writes.** A PUBLISH larger than the client's `Maximum Packet Size` closes with
  0x95; the client `Receive Maximum` caps in-flight QoS 1 at 64; packet IDs are allocated
  without colliding with in-flight IDs.
- **MQTT connection accounting.** Connection rows have a 90 s lease, are refreshed every 30 s,
  released on close, and pruned by the cron; rate counters and cursors have separate TTLs.
  The exact 32-connection limit is stricter than the reference's `> limit` check (which allows
  33), so this is a safe deviation rather than a bug.

### Cross-cutting

- **No commit was made.** The only filesystem change is this document.
- **No production third-party service was contacted.** All evidence is static reading of the
  checked-out trees plus the existing local proof artifacts.

---

## 7. Deployment-dependent and not verified

1. **TLS edge.** Realtime and MQTT WebSocket TLS are terminated at the Cloudflare edge; the
   reference's Swoole TLS adapter is not wired in `app/mqtt.php`. Close codes and handshake
   failures can differ depending on the edge's WebSocket implementation.
2. **MQTT Spectrum/TCP.** Raw TCP (`1883`) and TLS (`8883`) need Spectrum or an equivalent
   ingress. The `#[event(connect)]` handler exists but is unreachable without it; this is tracked
   as F21 in `docs/deployment.md:67` and §10.
3. **Client IP.** Realtime guest limits and abuse keys read `CF-Connecting-IP`; the reference
   uses the Swoole request IP. Behind a different proxy the bucket changes.
4. **Region.** The reference rejects a project whose `region` does not match `_APP_REGION`; the
   candidate has no such check, so multi-region Durable Objects need a placement policy.
5. **Worker/DO capacity.** The reference runs multiple Swoole workers with per-worker limits and
   a pub/sub firehose; the candidate runs one serialized DO per project. The numbers in §1.4 are
   not directly comparable for multi-worker deployments.
6. **Malformed-frame close behavior.** The reference delegates the 64 KB package limit to Swoole;
   the candidate checks it in application code. The exact transport close (1009 vs 1006 vs 1008)
   for a too-large WebSocket frame cannot be established statically and was not exercised here.
7. **Dynamic behavior not measured.** No load, timing, memory or real-network test was run. The
   candidate proofs (`realtime-edges-proof`, `presences-mqtt-proof`) are local Miniflare evidence
   and do not compare against the PHP reference.