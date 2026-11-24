# Server Users proof

`users-admin-proof.mjs` boots the Worker on a fresh local D1 state and exercises the
admin/server Users surface end to end.

## Covered

- `POST/GET/PATCH/DELETE /v1/users`, list search and queries, labels, prefs, status,
  email/phone verification and impersonator capability.
- Hashed user creation for `md5`, `bcrypt`, `argon2` (argon2i import),
  `argon2id`, `sha512`, `scrypt`, `phpass` and `scrypt-modified`, then an
  email/password sign-in with the original plaintext for every algorithm.
- Password rotation to the configured Argon2 costs, password history,
  personal-data refusal, empty-password clearing, session and MFA-challenge
  invalidation.
- Email and phone updates: normalized values, target identifier updates,
  identity/user uniqueness error shapes, pending token deletion, MFA challenge
  deletion and unconfirmed membership invite invalidation.
- Blocked users: sign-in refusal and existing-session refusal, then unblock.
- Impersonation discovery, credential redaction, write refusal and project
  isolation.
- User sessions, memberships, targets, JWTs, generic tokens and identity
  listing/deletion.
- Admin MFA update, TOTP authenticator deletion, recovery-code create/read/
  rotate, factor enforcement on server sessions and scope checks.
- Passkey administration: list, get, rename and delete. The reference exposes
  no admin create route; passkey registration is the account self-service flow.
- Delete cascades for sessions, tokens, MFA state/challenges, memberships,
  identities, legacy identity emails and passkeys, with the `user.delete` audit
  row.
- Audit rows for user, MFA and passkey mutations.

## Run

```sh
cd crates/fullboard/worker
CARGO_TARGET_DIR=/tmp/opencode/fullboard-users-target \
  RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

cd ../../..
node crates/fullboard/migration/fixtures/users-admin-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-users-state
```

The proof prints one JSON line with the passed scenario IDs.