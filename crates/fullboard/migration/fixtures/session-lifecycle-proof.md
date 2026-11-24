# Session lifecycle proof

Local evidence for the session cookie, JWT owner and rotation behavior in
`crates/fullboard/worker/src/session.rs`. The proof runs the Worker bundle under
Miniflare and uses the real `projects-sql` importer for the OAuth-capable
`account-proof` project; `session-proof-b` is a second bare project created for
cross-project checks.

## Running

```sh
# Build the bundle with the current session.rs (worker profile or development).
cd crates/fullboard/worker
worker-build --out-dir build -- --locked

cd ../migration
rm -rf /tmp/session-proof-data
node fixtures/session-lifecycle-proof.mjs \
  ../worker/build /tmp/session-proof-data ../../../target/debug/fullboard-migration
```

The last argument is the `fullboard-migration` binary (`cargo build -p
fullboard-migration`); the proof feeds it `fixtures/account-oauth-projects.jsonl`
through stdin.

## Assertions

| Scenario | Covers |
| --- | --- |
| `create_use_cookie_legacy_header_fallback` | Server-created session; use through the project cookie, `_legacy` cookie, `x-appwrite-session` and `X-Fallback-Cookies` |
| `cookie_attributes_and_every_credential_transport` | `Path=/`, `HttpOnly`, `SameSite=None` on the primary cookie, no `SameSite` on `_legacy`, no `Secure` on HTTP, no `Domain` on IP/localhost and `.host` on a custom host |
| `expired_session_refused_live_session_accepted` | A past `expires_at_ms` is refused; a live expiry is accepted |
| `invalidation_boundary_is_created_at_strictly_after` | `created_at_ms == sessions_invalidated_at_ms` is refused; `created_at_ms > sessions_invalidated_at_ms` is accepted |
| `logout_clears_cookies_and_replayed_credentials_are_refused` | Deletion cookies are empty with `Max-Age=0`; the replayed cookie and header are both refused and the row is gone |
| `deleted_user_sessions_and_jwts_are_gone` | Account deletion cascades sessions; the old cookie and a project-bound JWT are refused |
| `jwt_binds_project_session_owner_and_ambiguity` | Project-bound, legacy and sessionless JWTs; `projectId` isolation; an ambiguous session ID is refused for both token shapes; an owner row naming another project is refused |
| `session_renewal_and_rotation_lease_replay` | Renewal extends the stored expiry; an active `platform_session_refresh` lease refuses a second rotation; the wrong nonce cannot release it, the matching nonce can, and an expired lease is reclaimable |
| `oauth_provider_token_rotation_releases_lease` | `PATCH /v1/account/sessions/:id` rotates the sealed provider credentials, strips the tokens from `response`, returns `409 general_conflict` while a lease is active, and releases the lease on success |
| `cross_project_credentials_and_jwts_are_refused` | A project A cookie/header/lean JWT is refused on project B, including when the user ID also exists in B |
| `bulk_invalidation_refuses_old_sessions_and_accepts_new_ones` | `DELETE /v1/project/sessions` refuses the old session at resolution (the row still exists) and a session created after the timestamp works |

The proof prints one `ok <scenario>` line per group and a final JSON report.
Any failed assertion exits non-zero.

## Known limits

- `X-Debug-Fallback` is set by the reference on every request in its `user`
  resource. `session::resolve` has no response handle, so the Worker cannot emit
  it without changing the dispatcher/access call sites.
- The reference's console-root cookie domain (`_APP_CONSOLE_ROOT_SESSION`) and
  migration-host exception need `Env`/project data; this proof only covers the
  default host/IP rule.
- A session ID that is deleted and later recreated with the same ID and user has
  no generation tombstone: an old JWT for it would resolve the replacement. The
  owner table only records project ownership/ambiguity, matching the reference.
- The rotation lease lives in `account/sessions/refresh.rs`; the proof exercises
  its SQL contract and the HTTP path rather than editing that module.