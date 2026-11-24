# Teams lifecycle, role matrix and last-owner concurrency proof

Local, candidate-side proof for the 13 Teams contracts:

| Contract | Route |
| --- | --- |
| `createTeam` | `POST /v1/teams` |
| `getTeam` | `GET /v1/teams/:teamId` |
| `listTeams` | `GET /v1/teams` |
| `deleteTeam` | `DELETE /v1/teams/:teamId` |
| `updateTeamName` | `PUT /v1/teams/:teamId` |
| `getTeamPreferences` | `GET /v1/teams/:teamId/prefs` |
| `updateTeamPreferences` | `PUT /v1/teams/:teamId/prefs` |
| `createTeamMembership` | `POST /v1/teams/:teamId/memberships` |
| `getTeamMembership` | `GET /v1/teams/:teamId/memberships/:membershipId` |
| `listTeamMemberships` | `GET /v1/teams/:teamId/memberships` |
| `updateTeamMembership` | `PATCH /v1/teams/:teamId/memberships/:membershipId` |
| `deleteTeamMembership` | `DELETE /v1/teams/:teamId/memberships/:membershipId` |
| `updateTeamMembershipStatus` | `PATCH /v1/teams/:teamId/memberships/:membershipId/status` |

The proof boots the real Worker bundle in Miniflare, seeds five isolated
projects in D1, then drives those routes and reads back D1. It covers the
scenario gaps named by `docs/e2e-coverage.md`: concurrent last-owner removal,
pending owners, membership privacy, the role matrix and organization-header
isolation.

## Running

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-teams-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-teams-state

cd ../../..
node crates/fullboard/migration/fixtures/teams-lifecycle-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-teams-state/v3
```

Apply every migration first; the proof only seeds rows. It prints
`{"suite":"teams-lifecycle-proof","scope":"candidate","status":"passed",...}`
and exits non-zero on the first mismatch.

## Fixtures

| Project | Purpose |
| --- | --- |
| `teams-proof-a` | Normal project: lifecycle, invitations, role matrix, logs, isolation source |
| `teams-proof-b` | Second project: cross-project isolation |
| `teams-proof-private` | All `memberships*` privacy flags off: read/write filtering |
| `teams-proof-noinvites` | `auths.invites=false`: session refusal, key bypass |
| `console` | Console-only last-owner protection and concurrency |

Sessions use the base64 `{"id","secret"}` cookie form and SHA-256 secrets.
`proof-pending` is an imported invitation: its `invite_digest` is the SHA-256
of `proof-invitation-secret`, the same shape the user import writes. The
reference has no time-based invitation expiry; a link stays valid until it is
confirmed or the invitee address changes (the `platform_team_invites_invalidate`
trigger nulls the digest). The proof covers that voided/stale refusal as
`team_invalid_secret`.

## Role matrix

`GET` covers team, preferences and membership reads; writes are the routes
listed above. `key` means a project API key with the matching scope, which
bypasses team roles exactly as the reference's server mode does.

| Actor | Read | Prefs write | Rename / delete team | Invite | Update roles | Delete own | Delete other |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `teams.read` key | 200 | 401 `general_unauthorized_scope` | 401 scope | 401 scope | 401 scope | 401 scope | 401 scope |
| `teams.write` key | 401 scope | 200 | 200 / 204 | 201 | 200 | 204 | 204 |
| `teams.read`+`teams.write` key | 200 | 200 | 200 / 204 | 201 | 200 | 204 | 204 |
| Confirmed owner session | 200 | 200 | 200 / 204 | 201 | 200 | 204 | 204 |
| Confirmed non-owner session | 200 | 401 | 401 | 401 | 401 | 204 | 401 |
| Non-member session | 404 on team, 0 teams listed | 404 | 404 | 404 | 404 | – | – |
| Console developer + `X-Appwrite-Organization` | 200 | 401 | 401 | 401 | 401 | 204 | 401 |
| Console owner + `X-Appwrite-Organization` | 200 | 200 | 200 / 204 | 201 | 200 | 204 (unless last owner) | 204 |
| Key or owner session, console last owner | 200 | 200 | – | – | 400 `membership_downgrade_prohibited` | 400 `membership_deletion_prohibited` | same |

A pending invitation grants no read access: the invitee sees `404 team_not_found`
until the status route confirms the membership.

## Scenarios

| Scenario | Assertions |
| --- | --- |
| `team_crud_preferences_and_isolation` | List/get/update/delete, prefs round trip, duplicate id `409 team_already_exists`, self-hosted console refuses a second organization `403 organization_creation_prohibited`, key-created team has no membership, deleting a team with active memberships cascades them, cross-project and non-member reads/writes answer `404 team_not_found` |
| `scope_matrix` | `teams.read`, `teams.write`, `users.read` and `account` are enforced independently; a write-only key cannot read, a read-only key cannot write |
| `invitation_create_resend_and_collisions` | Invitation returns `confirm=false`, `joined` empty and a 64-hex digest; resend keeps the membership id, rotates the digest and mail revision, keeps pending roles; confirmed member `409 membership_already_confirmed`; duplicate custom id `409 membership_already_exists` without leaving an invitee account; `auths.invites=false` answers `501` for sessions but not keys; a supplied bad URL is still validated for keys; `roles` is required |
| `invitation_accept_replay_and_stale_refusals` | Guest acceptance sets `joined`/`confirm`, creates a session and verifies the address; replay `409`; wrong secret and a voided digest `401 team_invalid_secret`; changing the invitee address through `/users/:id/email` nulls the digest and the old link gets `401 team_invalid_secret`; an unknown team is resolved first (`404 team_not_found`) and a membership of another existing team is `404 team_membership_mismatch`; wrong user `401 team_invite_mismatch`; both addresses without a session `401` and with a session `200` without marking either verified; a phone-only import verifies the phone and creates a `provider=phone` session; empty secret `400` |
| `membership_privacy_reads_and_writes` | Lists and reads hide another member's `userId`/`userName`/`userEmail` but keep the caller's own; create and update responses always keep `userId` while hiding the foreign name/email; `/users/:id/memberships` reveals the target; `/account/memberships` reveals self and clears phone/accessedAt/mfa |
| `role_permission_matrix` | Owner reads/writes, member reads only, self-delete allowed, foreign delete `401`, invitations and role changes `401` for non-owners, team rename/delete `401`, a console developer keeps `401` with `X-Appwrite-Organization`, a console outsider sees `404`, and the last-owner guard is console-only |
| `console_last_owner_protection` | Downgrading or deleting the last confirmed owner `400 membership_downgrade_prohibited`/`membership_deletion_prohibited` for sessions and keys; a pending owner does not count and may still be changed or revoked; owner name changes work with the organization header |
| `concurrent_owner_removals_keep_an_owner` | Four console teams with two owners: concurrent demote+leave, demote+demote, leave+leave and demote+leave again each accept exactly one mutation, answer `400` for the other, leave exactly one confirmed owner and write exactly one membership event |
| `team_logs_and_event_atomicity` | A create/rename/prefs/invite/role/delete/team-delete sequence writes exactly seven audits with `team.create`, `team.update`, `membership.create`, `membership.update`, `membership.delete`, `team.delete` and the caller as actor; a guest acceptance records the membership update with an empty actor; refused mutations add no event |

## Deliberate limits

- Abuse limits are disabled for determinism; the rate-limit headers and the
  window itself are covered by the account proofs.
- Console `mode=admin` and impersonation are not part of this proof; the Worker
  refuses admin mode, so the console roles here are real console-team
  memberships.
- SMS invitations remain `503 general_phone_disabled`; only the e-mail link is
  exercised.
- Time-based invitation expiry does not exist in the reference. The stale case
  is a voided digest after an address change.
- The Worker refuses a blocked or password-reset account before accepting the
  invitation (`403 user_blocked` / `412 user_password_reset_required`); the
  reference confirms the membership and leaves those checks to later session
  use. The refusal is deliberate so an invitation cannot bypass account state.