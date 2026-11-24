# Realtime admin mode and impersonation proof

Local evidence for `mode=admin` and `X-Appwrite-Impersonate-User-Id` on
`/v1/realtime`. The frozen reference implements both for Console callers; the
Worker previously answered `realtime_policy_violation` for either header.

## Auth matrix

| Caller | Credentials | Result |
| --- | --- | --- |
| Guest | none, default mode | Unchanged: `guests` roles, subject to `realtimeGuests` |
| Project user | `a_session_<project>`, `x-appwrite-session` or project JWT | Unchanged: own roles and `account.<id>` channels |
| Project impersonator | project session + `X-Appwrite-Impersonate-User-Id` | Target user's roles, target `account.<id>` channels, `connected.user` is the target |
| Project non-impersonator | project session + the impersonation header | Header ignored; connects as the caller, exactly as the reference |
| Project target, blocked/unknown | project session + target id | `403 user_blocked` / `401 user_unauthorized`; never falls back to the caller |
| Console user, admin mode | `a_session_console` (or console JWT) + `mode=admin` | Project is resolved from the connection; no project session is accepted |
| Console member | same, no project membership | `401 user_unauthorized` |
| Console member scoped to another project | same | `404 project_not_found` |
| Console user in another organization | same | `401 user_unauthorized` |
| Console impersonator, admin mode | console session + target + `mode=admin` | Target membership roles in that project; `404` when the target only has another project's role; `403` when blocked |
| Standard key, admin mode | `x-appwrite-key: standard_…` + `X-Appwrite-Project` + `mode=admin` | Accepted when the key holds an event-family read scope; role audience is the project's own read permissions |
| Standard key without admin mode | `x-appwrite-key` | Ignored, as before: no key-only elevation |
| Any admin-mode request without a session/JWT/key | — | `401`; admin mode no longer degrades to a guest |

Revocation is checked before every delivery and on every message, not only at
connect: a signed-out console session, a removed/changed membership, a project
moved to another organization, a deleted/blocked impersonation target, a lost
`impersonator` flag or a deleted/expired key closes the socket with
`401`/`403` and releases its presence. Project isolation is structural: the
Durable Object is per project, target users are resolved inside the socket's
project (console users only in admin mode), and admin roles are filtered to
the project's own membership.

## Deliberate differences from the frozen reference

- An unknown impersonation target is refused with `401`. The reference silently
  ignores the header and connects as the caller. Refusing keeps a requested
  impersonation from being mistaken for a successful one.
- Admin mode requires a credential. The reference accepts an unauthenticated
  `mode=admin` connection as a guest; the Worker refuses it.
- A standard key is accepted in admin mode as a project-level reader whose
  audience is the project's read permissions. The reference ignores project
  keys on realtime, so this is additive and only reachable with an explicit
  valid key.

## Fixtures

| File | Contents |
| --- | --- |
| `realtime-admin-projects.jsonl` | `parity-admin-a`, `parity-admin-b`, both in `parity-admin-org-a`, with reader/writer/narrow keys |
| `realtime-admin-teams.jsonl` | `parity-admin-org-a`, `parity-admin-org-b` |
| `realtime-admin-users.jsonl` | console members/stranger/impersonator/targets and project users for A and B |
| `realtime-admin-databases.jsonl` | legacy `admin-db` in both projects |
| `realtime-admin-collections.jsonl` | `admin-items`, document security on, `tag` string attribute |
| `realtime-admin-proof.sql` | D1 checks for projects, memberships, sessions, keys, outbox ACLs and isolation |

The fixture session secrets are hashes of
`synthetic-session-parity-admin-<user>`; the scenario cookies and session
headers carry the base64 `{"id","secret"}` credential, as the SDKs do.

## Running the proof

Import the fixtures into fresh local reference and candidate states:

```sh
cd crates/fullboard/migration
for f in projects teams users databases collections; do
  cargo run -p fullboard-migration -- "$f-sql" < "fixtures/realtime-admin-$f.jsonl"
done
```

`projects-sql` must run before `users-sql` (the console organization teams are
written by `teams-sql`; load `teams-sql` before `users-sql` as well). Load the
SQL into the `PLATFORM` D1 database of each local Worker, then run the
cross-engine manifest:

```sh
cargo run -p fullboard-migration -- parity-realtime \
  http://127.0.0.1:8080 http://127.0.0.1:8787 \
  crates/fullboard/migration/scenarios/realtime-admin-impersonation.json
```

The candidate-only manifest covers the stricter refusals and the standard-key
extension:

```sh
cargo run -p fullboard-migration -- realtime-proof \
  http://127.0.0.1:8787 \
  crates/fullboard/migration/scenarios/realtime-admin-impersonation-proof.json
```

Then inspect the candidate D1 state with `fixtures/realtime-admin-proof.sql`.

## Scenarios

`realtime-admin-impersonation.json` pins:

1. `admin_mode_admits_console_members_and_refuses_others` — owner and
   restricted member accepted on the projects they can read; stranger `401`,
   other-org owner `401`, member scoped only to project B `404` on project A.
2. `admin_mode_receives_project_audience_only` — the admin socket and a project
   user receive the `read("any")` event; only Bob receives
   `read("user:admin-user-bob")`; only Carol receives her own event; the admin
   socket stays quiet for both user-scoped events.
3. `project_impersonation_uses_target_roles` — an impersonator's project session
   connects as Bob and receives Bob's event but not Carol's.
4. `impersonation_refuses_blocked_target` — `403`.
5. `impersonation_header_does_not_elevate_ordinary_caller` — a non-impersonator
   still connects as themselves.
6. `admin_mode_impersonation_uses_target_membership` — an admin impersonator
   connects as the target; a target whose only role belongs to project B is
   `404` on project A; a target without the organization membership is `401`;
   a blocked target is `403`.
7. `admin_mode_projects_are_isolated` — one admin session on both projects;
   each receives only its own project's event and stays quiet for the other.

`realtime-admin-impersonation-proof.json` adds:

1. `admin_mode_unknown_impersonation_target_is_refused` — both console and
   project targets that do not exist answer `401`.
2. `admin_mode_accepts_read_capable_standard_key` — a reader key connects with
   `user: null` and receives the project's `read("any")` event; a key with only
   `project.read` and a key from the other project are refused `401`.
3. `admin_mode_requires_credentials` — an unauthenticated admin-mode socket is
   refused `401`.

## What stays out

Presence is still refused on admin-mode connections (`subscriberId` is empty, as
in the reference) and works as the target on project impersonation. Console live
tail, account-key authentication and MQTT are untouched. The cross-engine
manifest does not include the stricter unknown-target step or standard-key
admin mode, because the frozen reference does not share that behaviour.