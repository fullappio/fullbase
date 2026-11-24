# Realtime edge-case proof

Local evidence for the realtime gaps listed in `docs/e2e-coverage.md` §4.1:
connection limits and slot reuse, guest policy, minimum-factor enforcement,
subscription query validation and limits, frame limits and message rate, presence
release on disconnect and revocation, and the console live tail.

## Fixtures

| File | Contents |
| --- | --- |
| `realtime-edges-state.sql` | `parity-realtime-edges` (guests allowed), `parity-realtime-edges-deny` (`realtimeGuests`), `parity-realtime-edges-guest-limit`, `parity-realtime-tail` (console-owned, admin mode only) with its organization, console membership, ordinary user and empty database/collection, users, sessions and the `standard_parity_realtime_edges` key |
| `realtime-edges-proof.sql` | Post-run D1 checks: no presence rows or holds, two presence delete events, revoked session gone, no `console.tail` producer rows, tail project events |
| `realtime-edges-proof.mjs` | Boots Miniflare on a migrated and seeded D1 database, runs the eight manifests through `fullboard-migration realtime-proof`, then checks invalid JSON/binary frames, the 120-message rate limit, the 128-guest cap, minimum-factor enforcement raised mid-session, the tail metadata shape and event families, and tail termination |

For the cross-engine campaign, seed the reference with the same IDs, users,
sessions, key digest (SHA-256 of `standard_parity_realtime_edges`) and project
policies. The only reference-specific shape is `realtimeGuests`, which belongs in
the project's `auths` map on the PHP side and in `platform_projects.auth_policy`
on the Worker side. Leave the reference limits at their defaults:
`_APP_LIMIT_REALTIME_CONNECTIONS=32`, `_APP_LIMIT_REALTIME_CHANNELS=100`,
`_APP_LIMIT_REALTIME_SUBSCRIPTIONS=100` and `_APP_LIMIT_REALTIME_QUERIES=100`.

## Scenarios

Registered in `parity_realtime::scenario_ids()` (cross-engine, backed by
`tests/e2e/Services/Realtime/RealtimeCustomClientTest.php` and
`tests/e2e/Services/Realtime/RealtimeCustomClientQueryTestWithMessage.php`):

1. `realtime-guest-policy.json` — guests allowed by default; refused at the
   handshake with `1008`; refused on a subscribe message with `401` while the
   socket stays open; allowed after authenticating on that socket; a signed-in
   connection bypasses the policy.
2. `realtime-connection-limits.json` — 32 sockets per user are accepted, the
   33rd is refused with `1008`, a guest socket is not held to the user's limit,
   and closing one connection frees the slot for a reconnect.
3. `realtime-limits.json` — 100 URL channels accepted and 101 refused with
   `1008`; more than 100 subscriptions in one frame refused with `1003`.

Candidate-only (the frozen reference differs or has no equivalent):

4. `realtime-subscription-limits-proof.json` — the 100-subscription,
   100-channel and 100-query connection budgets; unsupported `contains`, invalid
   `select`, empty logical query, 13-level nesting, invalid `subscriptionId` and
   invalid URL query. The Worker answers all of them with code `1003` and keeps
   the connection open.
5. `realtime-frame-limits-proof.json` — a non-string `type`, an unknown frame
   type and a 520 KB text frame each answer `1003` without closing the socket.
6. `realtime-minimum-factors-proof.json` — a session that still owes a factor is
   refused at the handshake with `401` (the reference connects it as a guest),
   cannot authenticate over a message, and a completed session connects with the
   `account.<id>` channel.
7. `realtime-presence-release-proof.json` — presence is deleted and announced
   when the socket closes; deleting the backing session closes the socket with
   `401`/`1008` and releases presence too.
8. `realtime-console-tail-proof.json` — `console.tail.<projectId>` is refused on
   a project socket (message and URL forms) and on a console connection whose
   session is valid; it is accepted on an admin-mode console connection to the
   project it administers, refused for an ordinary project user and for a tail
   naming another project, and it delivers the project's user and schema events
   with the reference's compact metadata.

`realtime-edges-proof.mjs` additionally covers what the manifest runner cannot
express: invalid JSON, a binary frame, the 120-message minute budget
(`1013` + close `1013`), the 128-guest per-address cap and its slot reuse, the
absence of presence rows and holds after release, raising `minimum_factors`
mid-session, the exact tail metadata key set (no payload body or credential),
the schema event family, and tail termination with `401`/`1008` on project
transfer and on membership removal.

## Running the proof

```sh
cargo +1.99.1 build -p fullboard-migration --offline

cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
cd ../../..

node crates/fullboard/migration/fixtures/realtime-edges-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-realtime-edges-state
```

The proof recreates the scratch directory, applies
`crates/fullboard/worker/migrations` and `realtime-edges-state.sql`, boots
Miniflare with local D1/R2/DO/queue bindings only, and prints one JSON record per
scenario. Last run: 33/33 passed on 2026-11-24.

## What stays out

The reference tails any project from a single `console` connection because its
event bus is global. A project Durable Object only owns one project's outbox, so
the Worker's tail is scoped to the connection's own project: the Console opens
`/v1/realtime?project=<projectId>` with `x-appwrite-mode: admin` and the console
session for each project it tails. Tailing the `console` project itself, and the
reference's per-tail token bucket with `console.tail.stats` frames, are not
implemented; the Worker streams every pending outbox row of the tailed project.