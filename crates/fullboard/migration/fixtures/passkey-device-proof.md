# Passkey and account-device proof

Runs the real worker bundle under Miniflare with two isolated projects and a synthetic ES256
authenticator. It proves the passkey ceremonies, credential storage, replay/expiry/origin/RP/counter
checks, and the account-device lifecycle, rotation, revocation and cross-user/cross-project denial.

```sh
worker-build --profile worker --out-dir build -- --locked
node crates/fullboard/migration/fixtures/passkey-device-proof.mjs \
  crates/fullboard/worker/build /tmp/passkey-device-proof-state \
  target/debug/fullboard-migration
```

`passkey-device-projects.jsonl` holds the two projects. The proof seeds users directly in D1 and
imports the projects with `fullboard-migration projects-sql`, so it needs a fresh persistence
directory.

## Scenarios

| Scenario | Contract |
|---|---|
| `registration_restart_and_verification` | Abandoned registration restart keeps options, challenge and stored record on one user handle; verified record stores the credential digest, clears `challenge_id`, keeps `relying_party`, and keeps verification material sealed |
| `passkey_list_get_and_rename` | List/get expose only public metadata; rename updates the name; an empty name is refused |
| `passkey_cross_user_and_cross_project_denial` | Another user and another project cannot read, rename, delete or consume the passkey or its challenge |
| `assertion_token_and_two_factor_session` | ES256 assertion yields a one-time token that exchanges for a session with `passkey` + `userVerification` factors |
| `assertion_challenge_replay_refused` | A consumed authentication challenge returns `user_invalid_token` |
| `assertion_wrong_origin_rp_uv_backup_and_expiry_refused` | Wrong origin, wrong RP ID hash, missing UV, changed backup eligibility and an expired challenge are refused |
| `counter_must_increase` | A counter equal to or below the stored value is refused; a strictly greater value is accepted |
| `registration_origin_and_replay_refused` | Wrong registration origin is refused and consumes the challenge; a duplicate credential returns `user_passkey_already_exists`; deleting a verified passkey stops sign-in |
| `device_adopts_proven_session` | Creating a device with a proven session cookie adopts it as the active session |
| `device_key_adopts_proven_session` | A project-key request still adopts the session its cookie proves, and receives the device secret |
| `device_create_get_and_idempotence` | Guest create returns an empty device; the credential resolves it; create is idempotent; a device alone does not sign in |
| `device_rotation_and_two_accounts` | Sign-in rotates the device credential; the old credential stops resolving; two accounts stay held with the newest active |
| `device_switch_rotation_and_cross_user_isolation` | Switching rotates the chosen session secret, invalidates its previous copy, refuses a session the device does not hold, and rejects the device in another project |
| `device_delete_revokes_sessions` | Deleting the device removes every held session and the device credential, and a repeat delete is not found |

All 14 scenarios pass against a worker bundle built from a clean worktree at `b471b11` with the
passkey and device fixes in this branch (the shared working tree had unrelated in-progress modules
at that moment).