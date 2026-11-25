# Release checklist — Rust Worker on Cloudflare

Operational checklist to ship `work/migration-rust-cloudflare`: freeze a
candidate, prove it locally, provision the Cloudflare account, deploy once,
verify, and know how to get back.

| | |
|---|---|
| Scope | The Rust/Cloudflare target in `crates/fullboard/worker` and the release tooling in `crates/fullboard/migration` |
| Branch | `work/migration-rust-cloudflare` |
| Snapshot used to write this checklist | 2026-11-25, HEAD `f898f6fc8b`, 33 dirty entries (documentation work in progress), **127** migration files, bundle present |
| Status | **Target-state. Nothing here was executed to produce this document.** Phases 3–7 are blocked on this machine (see [Blocked register](#blocked-register)); the task was documentation-only and ran no cargo, build or deploy command. |
| Audience | The release engineer named in the release ticket, with the on-call operator, the parity owner, the security reviewer and the Cloudflare account owner |
| Rule of precedence | The cited owner document and the source file win over this checklist. Re-derive every count before quoting it. |

## Read this first

1. **A green local run does not authorise the deploy.** The only deploy gate is
   [D4.1](#phase-4--first-deploy-and-smoke) — a clean tree plus a passing
   `verify-candidate` on the deploy candidate.
2. **Phases 0–1 and most of Phase 2 run on this machine** (Rust 1.99.1,
   `worker-build` 0.8.7, Wrangler 4.166.0, Node 24 are installed). **Phases 3–7
   do not**: there are no Cloudflare credentials or resources, no
   PHP/Composer/Docker for the reference, and no Bun for the Console. Every
   affected step is marked.
3. **Never freeze or deploy a dirty tree.** `freeze-candidate` refuses one;
   `--allow-dirty` exists but a dirty freeze is **not** a release candidate
   (RFC §3).
4. **A skipped step is not a passed step.** If a blocking step cannot run, record
   an explicit waiver in the release ticket with its limitation ID. Do not mark
   it green.

## Owner roles

Assign a named person to every role in the release ticket before P0.1.

| Code | Role | Responsibility |
|---|---|---|
| `REL` | Release engineer | Drives the checklist, owns the freeze, the deploy gate and the release record |
| `OPS` | On-call operator | Cloudflare account, provisioning, deploy, rollback, observability |
| `QA` | Parity owner | Local campaign, reference A, candidate B, parity report |
| `SEC` | Security reviewer | Secret handling, security finding sign-off, runtime re-verification |
| `DOC` | Documentation owner | Definition-of-done evidence, report archive, this checklist |
| `PLAT` | Platform/account owner | Workers Paid plan, Email Sending, `worker_loaders` allowlist, DNS zones |

## Shell variables

Set these once in the release shell, from the repository root (`FB` must be the
absolute repository path). Every command below assumes them; none contains a
secret value.

```sh
export FB="$PWD"                              # repository root
export WORKER="crates/fullboard/worker"
export WR="$FB/$WORKER/node_modules/.bin/wrangler"
export TGT=/tmp/opencode/migration-target
export BIN="$TGT/debug/fullboard-migration"
export CAND=/tmp/opencode/candidate            # C1: campaign candidate (outside the repo)
export MAN=/tmp/opencode/candidate-manifest.json
export DEPLOY=/tmp/opencode/candidate-deploy   # C2: deploy candidate (outside the repo)
export MAN2=/tmp/opencode/candidate-deploy-manifest.json
export CAMP=/tmp/opencode/final-campaign
export SECRETS="$HOME/.config/fullboard/secrets.json"
export API_HOST=api.example.com                # the promoted API host
export CONSOLE_URL=https://console.example.com
export REF_PORT=8080                           # PHP reference loopback port
export CAND_PORT=8787                          # Worker loopback port
```

## Sequencing notes

The phase order below is the safe order, not the RFC's prose order. Three
constraints force it:

- **Two freezes, one delta.** `freeze-candidate` hashes `wrangler.toml`
  (`crates/fullboard/migration/src/candidate.rs` `REQUIRED`). The real
  `database_id` only exists after provisioning pass 1, so the promoted config is
  committed *after* the campaign. C1 (campaign) is frozen first; C2 (deploy) is
  frozen after promotion; the manifest delta must be exactly `wrangler.toml`.
  The bundle is byte-identical, which is what carries the campaign evidence to
  the deploy.
- **Pass 2 executes the deploy.** `provision-cloudflare.sh --apply` has no
  stop-before-deploy: its second pass runs migrations, secrets, build, deploy and
  verify. That pass is therefore Phase 4, behind the deploy gate — not Phase 3.
- **The campaign must run before promotion.** `run-local-campaign.sh` hardcodes
  the local database name `fullboard-platform-local`; against the promoted
  config it fails to resolve. Do not re-run the campaign after C3.6.

## Conflicts between existing documents, resolved here

| Conflict | Resolution in this checklist |
|---|---|
| `deployment.md` §15.3 recommends an `[env.production]` section; `provisioning.md` §11 says `--check` fails closed on any `[env.*]`. | Promote the **top-level** config. The release path is the script, so the script's constraint wins. Consequence: local `wrangler dev` afterwards uses production names (state stays local under `--local`). Record a post-release follow-up to split dev/prod config. |
| `final-report.md` §10.5 copies a shorter file set than `candidate.rs` requires. | Use the `REQUIRED` set in `candidate.rs`: `Cargo.lock`, `entry.mjs`, `runtime_catalog.jsonl`, `wrangler.toml`, `build/{graphql.rs,index.js,index_bg.wasm,worker/shim.mjs}`, plus `migrations/`. F1.3 copies exactly that. |
| E2E counts differ: `final-report.md` says 140 manifests / 2,970 scenarios; `e2e-coverage.md` (later snapshot) says 158 / 3,118, 149 registered / 3,063, 9 candidate-only / 55. | `e2e-coverage.md` is the owner document and the later snapshot. Quote it, and re-derive with L2.1. |
| Migration count is 126 in `deployment.md`/RFC and 127 in the working tree. | Re-derive with `ls $WORKER/migrations/*.sql \| wc -l`; reconcile the replay fixture in P0.9 before freezing. |

---

## Phase 0 — Pre-flight

**Gate:** P0.1–P0.9 pass, the tree is committed, and the release ticket records
the commit, the tool versions and the measured counts. Runnable on this machine.

**P0.1 — Record the release identity** (owner: `REL`; blocked: no)

```sh
git rev-parse HEAD
git status --porcelain
```

**Expected:** HEAD recorded in the ticket; the dirty list is empty, or contains
only changes already staged for the release commit. `freeze-candidate` refuses a
dirty tree, so anything listed here must land before Phase 1.

**If it fails:** commit or stash each entry and classify it. Never "clean" with
`git checkout -- .`.

**P0.2 — Disk and build concurrency** (owner: `REL`; blocked: no)

```sh
df -h "$HOME" | tail -1
pgrep -fa worker-build || true
```

**Expected:** at least 30 GB free; no `worker-build` or `cargo build` of this
workspace running. Budget: the Wasm bundle is ~5.7 MiB gzip, the target tree
several GB.

**If it fails:** clean `target/`, `/tmp/opencode/*-target` and stale
`crates/fullboard/worker/.wrangler/state` copies. Do not start a second
`worker-build`; two concurrent builds corrupt the shared `build/` output.

**P0.3 — Toolchain pins** (owner: `REL`; blocked: no)

```sh
rustc +1.99.1 --version
rustup target list --installed --toolchain 1.99.1 | grep wasm32-unknown-unknown
worker-build --version
node --version
"$WR" --version
```

**Expected:** `rustc 1.99.1…`; `wasm32-unknown-unknown`; `worker-build 0.8.7`;
Node 24 or newer; `wrangler 4.166.0`. The default `rustc` on this machine is
**1.95.0**, so every cargo command below pins `+1.99.1` and every build exports
`RUSTUP_TOOLCHAIN=1.99.1`.

**If it fails:** install the exact pins from `deployment.md` §14.1. Do not
substitute a newer toolchain: the compatibility date and `worker` crate are
pinned to this build.

**P0.4 — Lockfile integrity** (owner: `REL`; blocked: no; needs network for `npm ci`)

```sh
cargo +1.99.1 fetch --locked
npm --prefix "$WORKER" ci --ignore-scripts --no-audit --no-fund
git diff --exit-code -- Cargo.lock "$WORKER/package-lock.json"
```

**Expected:** exit 0 and no lockfile diff. `npm ci` replaces `node_modules` and
needs network; if the lock is unchanged and `node_modules` is warm, record the
skip instead of reinstalling.

**If it fails:** stop. A changed lockfile means the pins moved and the frozen
candidate would not reproduce this build.

**P0.5 — Format** (owner: `REL`; blocked: no)

```sh
cargo +1.99.1 fmt --all -- --check
```

**Expected:** exit 0, no diff.

**If it fails:** `cargo +1.99.1 fmt --all`, review the diff, commit it, re-run
P0.1. If the component is missing, install it with
`rustup component add rustfmt --toolchain 1.99.1`.

**P0.6 — Type-check** (owner: `REL`; blocked: no)

```sh
CARGO_TARGET_DIR="$TGT" cargo +1.99.1 check --offline -p fullboard-worker
```

**Expected:** exit 0. Record the warning count; the last recorded baseline is
45 warnings, 0 errors. Keep the target directory out of the repository.

**If it fails:** any error blocks. A warning-count increase is reviewed but not
blocking; a new `deny`-level lint is blocking.

**P0.7 — Foundation tests** (owner: `REL`; blocked: no)

```sh
CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target cargo +1.99.1 test --offline \
  -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale \
  -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent -p php-std
```

**Expected:** 403 cases, **399 pass, 4 fail** (`utopia-validators` 1,
`utopia-image` 3). This baseline is **not green**; do not report the suite as
passing. The gate is "no failure beyond the recorded four".

**If it fails:** a fifth failure blocks the release until fixed or explicitly
accepted in the ticket. Attach the full test output.

**P0.8 — Build the migration tool** (owner: `REL`; blocked: no)

```sh
CARGO_TARGET_DIR="$TGT" cargo +1.99.1 build --locked --offline -p fullboard-migration
"$BIN" 2>&1 | grep -q freeze-candidate && echo BINARY-OK
```

**Expected:** the build exits 0 and prints `BINARY-OK`; the usage line lists
`files|contracts|…|freeze-candidate|verify-candidate|…`.

**If it fails:** stop; every later phase depends on this binary.

**P0.9 — Schema replay gate** (owner: `QA`; blocked: no; writes one fixture)

```sh
node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs
```

**Expected:** 14/14 `pass`, exit 0. **At this snapshot it fails:** the fixture's
`EXPECTED.migrations` is 126 and the tree has 127 files. Update `EXPECTED` to the
measured values — at minimum `migrations`, plus `plainTables`, `triggers` or
`indexes` if the new migration adds objects — commit, and re-run.

**If it fails:** never edit or renumber a migration to satisfy the fixture —
migrations are append-only and renaming an applied file re-runs it. Fix the
constants or fix the migration. This is the only Phase 0 step that writes to the
tree; it must land before the freeze.

---

## Phase 1 — Candidate freeze (C1)

**Gate:** C1 verifies cleanly and its inventory covers every required release
artifact. Runnable on this machine.

**F1.1 — Build the release bundle** (owner: `REL`; blocked: no)

```sh
cd "$FB/$WORKER"
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
cd "$FB"
```

**Expected:** exit 0 and `build/index.js`, `build/index_bg.wasm`,
`build/worker/shim.mjs`, `build/graphql.rs`. The build must run inside the full
repository: `build.rs` reads PHP config and sources.

**If it fails:** fix and rebuild. Never freeze a stale `build/` directory.

**F1.2 — Freshness and size** (owner: `REL`; blocked: no)

```sh
find "$FB/$WORKER/src" -name '*.rs' -newer "$FB/$WORKER/build/index_bg.wasm" -print -quit | wc -l
gzip -c "$FB/$WORKER/build/index_bg.wasm" | wc -c
```

**Expected:** `0` newer source files; gzip size above 3,000,000 and below
10,485,760 bytes (last measured ~5.7 MiB). Over the free limit means Workers
Paid is required; over 10 MiB means the deploy will fail.

**If it fails:** rebuild (F1.1). A size regression needs a bundle-size review
before the freeze.

**F1.3 — Assemble the candidate directory** (owner: `REL`; blocked: no)

```sh
rm -rf "$CAND"
mkdir -p "$CAND/build/worker"
cd "$FB"
cp Cargo.lock "$WORKER/entry.mjs" crates/fullboard/runtime_catalog.jsonl \
   "$WORKER/wrangler.toml" "$WORKER/package-lock.json" "$CAND/"
cp "$WORKER/build/graphql.rs" "$WORKER/build/index.js" "$WORKER/build/index_bg.wasm" "$CAND/build/"
cp "$WORKER/build/worker/shim.mjs" "$CAND/build/worker/"
cp -r "$WORKER/migrations" "$CAND/migrations"
find "$CAND" -type f | sort
```

**Expected:** the tree above, outside the repository. This is the exact
`REQUIRED` set in `candidate.rs`; the shorter list in `final-report.md` §10.5 is
not sufficient.

**If it fails:** `freeze-candidate` names the missing required artifact. Do not
add unrelated files to "help" the manifest; everything in the directory is
hashed.

**F1.4 — Freeze C1** (owner: `REL`; blocked: no)

```sh
"$BIN" freeze-candidate "$CAND" > "$MAN"
jq -r '.version, .reference, .candidate' "$MAN"
```

**Expected:** exit 0; `version: 1`, reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`, candidate = the P0.1 commit.

**If it fails:** `the source tree must be committed` → commit; `provide a
directory containing only the prepared release artifacts` → move `$CAND` outside
the repository. Do **not** reach for `--allow-dirty`.

**F1.5 — Verify C1** (owner: `REL`; blocked: no)

```sh
"$BIN" verify-candidate "$CAND" "$MAN"
jq -r '.artifacts | keys[]' "$MAN" | grep -E '^(build/|migrations/|Cargo.lock|entry.mjs|runtime_catalog.jsonl|wrangler.toml)'
```

**Expected:** exit 0; the inventory lists all required names and at least one
`migrations/*.sql`.

**If it fails:** a non-reproducible freeze is a stop. Rebuild from F1.1.

---

## Phase 2 — Local campaign

**Gate:** the full automated campaign exits 0 with zero failures on the frozen
C1, C1 still verifies, and every blocking prerequisite is either run or waived.
Runnable on this machine except L2.7 and L2.8.

**L2.1 — Proof and manifest inventory** (owner: `QA`; blocked: no)

```sh
crates/fullboard/migration/run-local-campaign.sh --list
```

**Expected:** the proof inventory, the registered parity manifests and the
command templates. Record the counts; the owner document at its last snapshot
says 158 manifests, 149 registered (124 HTTP + 25 realtime), 9 candidate-only.

**If it fails:** a manifest registered in `src/parity_http.rs` or
`src/parity_realtime.rs` but absent on disk is a stop.

**L2.2 — Migration replay inside the campaign** (owner: `QA`; blocked: no)

```sh
crates/fullboard/migration/run-local-campaign.sh "$CAND/build" "$CAMP" \
  --only migrations-replay-proof
```

**Expected:** exit 0, 14/14.

**If it fails:** see P0.9. A schema drift means the migrations no longer produce
the schema the rest of the repository expects.

**L2.3 — Full automated campaign** (owner: `QA`; blocked: no)

```sh
crates/fullboard/migration/run-local-campaign.sh "$CAND/build" "$CAMP" --keep-going
```

**Expected:** exit 0 and `failed 0`; record passed / manual-not-run / seeds-skipped
separately. The last recorded run was 39 passed, 0 failed, 68 manual, 3 seeds.
`--keep-going` exposes every failure in one run; a single failure still exits 1.

**If it fails:** any failed proof blocks. A manual proof that did not run is
recorded as "not run", never as "passed". Attach the campaign log to the ticket.

**L2.4 — Candidate unchanged after the campaign** (owner: `REL`; blocked: no)

```sh
"$BIN" verify-candidate "$CAND" "$MAN"
```

**Expected:** exit 0.

**If it fails:** the campaign or an operator mutated an artifact. Discard the
campaign result and restart at F1.1; the evidence no longer describes C1.

**L2.5 — Security proofs, runtime** (owner: `SEC`; blocked: no)

```sh
crates/fullboard/migration/run-local-campaign.sh "$CAND/build" /tmp/opencode/security-campaign \
  --only vcs-proof,storage-encryption-proof,s3-gateway-proof,avatars-proof,webhooks-proof,migrations-api-proof
```

**Expected:** exit 0. Attach the log so findings 1, 2, 3, 5, 6, 7, 8, 9, 11, 15,
16 and 20 in `security-verification.md` move from "code-verified" to
"runtime-verified". Only storage encryption has a recorded pass today.

**If it fails:** the finding reopens. Do not ship with a failing proof for a
Critical or High finding; record the failure and stop.

**L2.6 — Load profiles** (owner: `QA`; blocked: no; heavy — run on `mabzawork`)

Seed two synthetic tenants, start the candidate on loopback, upload the storage
objects, then run the profiles:

```sh
export SEED=/tmp/fullboard-load/seed
export RUN=/tmp/fullboard-load/state
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --binary "$BIN" --state "$RUN" --apply

cd "$FB/$WORKER"
npx wrangler dev --local --persist-to "$RUN" --port 8787 --no-bundle &
sleep 5
cd "$FB"
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --origin http://127.0.0.1:8787 --upload-only

node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest "$SEED/seed-manifest.json" \
  --profile nominal --warmup 600 --duration 1200 --concurrency 16 \
  --out /tmp/fullboard-load/nominal
```

Repeat the last command for `peak` (`--concurrency 64`) and `noisy`
(`--concurrency 48`), changing `--out` accordingly.

**Expected:** three runs complete; p50/p95/p99, error rate and throughput
recorded. The repository defines no pass threshold, so the gate is "no crash, no
timeout storm, error rate recorded and explained".

**If it fails:** a crash or a saturated run is a blocking result, not a number to
hide. Note the harness limits (HTTP only: health, records, storage download,
messaging; no WebSocket, MQTT, functions or fault injection —
`docs/load-run.md` §9). RFC §3 requires the profile runs; if they cannot run,
record an explicit waiver and do not claim full parity.

**L2.7 — Reference A prerequisites** (owner: `QA`; **blocked: PHP/Docker**)

```sh
command -v php composer docker
curl -sS -o /dev/null -w '%{http_code}\n' "http://127.0.0.1:$REF_PORT/v1/health"
```

**Expected:** `php`, `composer`, `docker` present; reference databases up; the
reference answering on a loopback port distinct from the candidate.

**If it fails:** no A/B scenario can run and Phase 7 cannot pass. Unblocks with a
host carrying the reference stack (RFC §3 "Référence A"). A local capture is
acceptable only when traceable to the reference commit and covering the required
observations.

**L2.8 — Console build prerequisites** (owner: `DOC`; **blocked: Bun**)

```sh
cd apps/console
bun install
bun run check
bun run build
bun run e2e
```

**Expected:** all four exit 0, e2e green.

**If it fails:** the Console UI is not part of this release; the Worker serves
redirects and APIs only (LIM-74). Record the waiver and keep `_APP_CONSOLE_URL`
pointing at a separately hosted console.

---

## Phase 3 — Cloudflare provisioning (pass 1, promotion, gateway)

**Gate:** `--check` reports `ready for --apply`, the promoted config is committed,
and C2 verifies with a one-artifact delta. **Every step except C3.2, C3.6 and
C3.8 is blocked on Cloudflare credentials/resources in this environment.**

**C3.1 — Account, plan and entitlements** (owner: `OPS`; **blocked: Cloudflare**)

```sh
export CLOUDFLARE_ACCOUNT_ID=...      # 32 hex characters
export CLOUDFLARE_API_TOKEN=...       # never echoed, never committed
"$WR" whoami
```

**Expected:** the account id matches; the token can edit Workers Scripts, D1, R2,
Queues and Durable Objects (Email Sending separately). Confirmed outside the
repository: Workers **Paid**; Email Sending enabled on the zone with a verified
`AUTH_EMAIL_FROM` sender; `worker_loaders` beta allowlist; the zone for
`$API_HOST` active on the account.

**If it fails:** a missing token scope fails at the first command that needs it,
not at preflight (`provisioning.md` §11). A free plan cannot upload a ~5.7 MiB
gzip bundle and does not persist Workers Logs.

**C3.2 — Build and protect the secrets file** (owner: `SEC`; blocked: no)

```sh
umask 077
mkdir -p "$(dirname "$SECRETS")"
cat > "$SECRETS" <<'JSON'
{
  "_APP_OPENSSL_KEY_V1": "<openssl rand -base64 48>",
  "AUTH_EMAIL_FROM": "noreply@example.com",
  "_APP_DOMAIN": "api.example.com",
  "_APP_CONSOLE_URL": "https://console.example.com"
}
JSON
chmod 600 "$SECRETS"
ls -l "$SECRETS"
```

**Expected:** mode `-rw-------`; key at least 32 characters and not the tracked
`your-secret-key` placeholder; `_APP_DOMAIN` a host without scheme; console URL
`http(s)`.

**If it fails:** `--check` rejects the placeholder, a scheme or path in
`_APP_DOMAIN`, `_APP_ENV=development`, the mock JWK and the three fixture
origins, and warns on a group-readable file or a dotenv file (`$` expansion can
corrupt the key). Prefer JSON. Never commit this file; remove it after D4.11.

**C3.3 — Baseline check on the tracked config** (owner: `OPS`; **blocked: Cloudflare**)

```sh
crates/fullboard/migration/provision-cloudflare.sh --check --secrets-file "$SECRETS"
```

**Expected:** exit 2 with exactly three post-resource blockers: the placeholder
`database_id`, 8/8 resource names ending in `-local`, and no ingress. With
credentials missing it also reports two credential blockers (five total).

**If it fails:** any *other* blocker is a real config defect. Five blockers means
the credentials are not exported; fix the shell, not the config.

**C3.4 — Dry run** (owner: `OPS`; **blocked: Cloudflare**)

```sh
crates/fullboard/migration/provision-cloudflare.sh --dry-run --secrets-file "$SECRETS"
```

**Expected:** exit 0 and the ordered command list, D1 first, DLQ before the
events queue, deploy last (25 commands without a secrets file, 23 with it in the
recorded run; the count varies with secret sources).

**If it fails:** exit 2 is a config or prerequisite error. Do not apply.

**C3.5 — Apply pass 1: create resources** (owner: `OPS`; **blocked: Cloudflare**)

```sh
FULLBOARD_PROVISION_YES=1 \
  crates/fullboard/migration/provision-cloudflare.sh --apply --secrets-file "$SECRETS"
```

**Expected:** exit **1** with
`config promotion required (docs/provisioning.md section 5)`, after creating D1
`fullboard-platform`, the five R2 buckets, the DLQ and `fullboard-events`.
Nothing is migrated and nothing is deployed. Record the printed D1 id.

**If it fails:** "already exists" is treated as success. A real failure stops at
that stage; fix it and rerun the same command (every stage is idempotent). Never
delete resources to "retry cleanly"; deleting a queue breaks its consumer.

**C3.6 — Promote the configuration** (owner: `REL`; blocked: no)

```sh
cd "$FB/$WORKER"
"$WR" d1 info fullboard-platform --json      # copy the id printed by pass 1 / this command
$EDITOR wrangler.toml                      # ${EDITOR:-vi}
git diff -- wrangler.toml
git add wrangler.toml
git commit -m "Promote Worker configuration for the production account"
```

**Expected:** the diff contains exactly: `database_name`/`database_id`, the five
`bucket_name` values, producer and consumer `queue`,
`dead_letter_queue`, a route
(`routes = [{ pattern = "api.example.com", custom_domain = true }]`), and
`[vars]` (`APP_ENV=production`, `_APP_DOMAIN`, `_APP_CONSOLE_URL`,
`_APP_OPENSSL_KEY_CURRENT=1`, `APP_LOCALE`, `APP_STORAGE_*`). `_APP_ENV` must not
be `development`.

**If it fails:** do **not** add `[env.production]` — `--check` fails closed on any
`[env.*]` section (`provisioning.md` §11), which would block the release path.
Promote top-level and open a post-release follow-up to split dev/prod config.
Record that local `wrangler dev` now uses production names and that
`run-local-campaign.sh` must not be re-run (its hardcoded
`fullboard-platform-local` no longer resolves).

**C3.7 — Ingress and custom-domain pre-check** (owner: `OPS`; **blocked: Cloudflare**)

```sh
dig +short "$API_HOST"
curl -sS -o /dev/null -w '%{http_code}\n' "https://$API_HOST/v1/health" || true
```

**Expected:** the host is inside an active zone on the account; before the deploy
a `000`, `404` or `502` is expected because no Worker is bound.

**If it fails:** a host outside the account's zones needs a `route` with
`zone_name` instead of `custom_domain`. The provisioning script never creates
DNS records or routes; fix the config before deploying.

**C3.8 — Freeze C2 (deploy candidate) and prove the delta** (owner: `REL`; blocked: no)

```sh
rm -rf "$DEPLOY"
mkdir -p "$DEPLOY/build/worker"
cd "$FB"
cp Cargo.lock "$WORKER/entry.mjs" crates/fullboard/runtime_catalog.jsonl \
   "$WORKER/wrangler.toml" "$WORKER/package-lock.json" "$DEPLOY/"
cp "$WORKER/build/graphql.rs" "$WORKER/build/index.js" "$WORKER/build/index_bg.wasm" "$DEPLOY/build/"
cp "$WORKER/build/worker/shim.mjs" "$DEPLOY/build/worker/"
cp -r "$WORKER/migrations" "$DEPLOY/migrations"
"$BIN" freeze-candidate "$DEPLOY" > "$MAN2"
"$BIN" verify-candidate "$DEPLOY" "$MAN2"
jq -S '.artifacts' "$MAN"  > /tmp/opencode/c1-artifacts.json
jq -S '.artifacts' "$MAN2" > /tmp/opencode/c2-artifacts.json
diff /tmp/opencode/c1-artifacts.json /tmp/opencode/c2-artifacts.json
```

**Expected:** verify exits 0; the diff shows **exactly one** changed artifact,
`wrangler.toml`. `.candidate` (the commit) also differs by the promotion commit,
which is intended. The bundle, lockfiles and migrations are byte-identical, so
the campaign evidence applies to C2.

**If it fails:** any other artifact differs — rebuild (F1.1), re-freeze C1 and
re-run the campaign. Do not proceed on a partial match.

**C3.9 — Ready check on the promoted config** (owner: `OPS`; **blocked: Cloudflare**)

```sh
crates/fullboard/migration/provision-cloudflare.sh --check --secrets-file "$SECRETS"
crates/fullboard/migration/provision-cloudflare.sh --dry-run --secrets-file "$SECRETS"
```

**Expected:** `result: ready for --apply`, exit 0; the dry run lists migrations,
secrets, build and deploy against the promoted names.

**If it fails:** exit 2 names the remaining blocker. Fix the config; do not
deploy around it.

---

## Phase 4 — First deploy and smoke

**Gate:** D4.1–D4.11 pass, or every failure is understood and accepted before
traffic stays open. D4.1 and D4.11 are local; **D4.2–D4.8 and D4.10 are blocked on
Cloudflare**, D4.9 on **Bun**.

**D4.1 — Deploy gate (the only authorisation to upload)** (owner: `REL`; blocked: no)

```sh
test -z "$(git status --porcelain)"
"$BIN" verify-candidate "$DEPLOY" "$MAN2"
echo DEPLOY-CANDIDATE-OK
```

**Expected:** `DEPLOY-CANDIDATE-OK`, clean tree, C2 verified.

**If it fails:** stop. No deploy without this gate, even if pass 1 succeeded.

**D4.2 — Apply pass 2: migrations, secrets, build, first deploy** (owner: `OPS`; **blocked: Cloudflare**)

```sh
FULLBOARD_PROVISION_YES=1 FULLBOARD_BASE_URL="https://$API_HOST" \
  crates/fullboard/migration/provision-cloudflare.sh --apply --secrets-file "$SECRETS"
```

**Expected:** exit 0. `d1_migrations` count equals
`ls "$WORKER"/migrations/*.sql | wc -l`; `secret list` shows the four names; the
build dry-run passes before upload; the deploy is listed; the optional health
checks pass.

**If it fails:** the script stops at the first failing stage. Fix and rerun the
same command; stages are idempotent. A failed migration leaves earlier files
applied — inspect `d1_migrations` and follow R5.3; never delete rows to "clean
up". A deploy failure after upload is a rollback (R5.2), not a retry loop.

**D4.3 — Record the deployed identity** (owner: `REL`; **blocked: Cloudflare**)

```sh
"$WR" deployments list --name fullboard --json | tee /tmp/opencode/deployments.json
"$WR" versions list --name fullboard --json | tee /tmp/opencode/versions.json
sha256sum "$MAN2"
```

**Expected:** the new version id and timestamp recorded in the ticket together
with the C2 manifest hash.

**If it fails:** no deployment listed means the upload did not happen; re-read
D4.2. `/v1/health/version` returns a static `2.7.2` and is **not** a build id —
never use it as release identity (`operations.md` §9.3).

**D4.4 — Health and locale smoke** (owner: `OPS`; **blocked: Cloudflare**)

```sh
for r in health health/version health/db health/storage health/cache health/pubsub locale; do
  printf '%-16s ' "$r"
  curl -sS -o /tmp/opencode/health.json -w '%{http_code}\n' "https://$API_HOST/v1/$r"
done
```

**Expected:** `200` for every route; `/v1/health` returns
`{"name":"http","status":"pass","ping":0}`; `/v1/health/db` reads the `console`
project; `/v1/health/storage` writes/reads/deletes a probe in the four original
buckets; `/v1/locale` returns the configured locale.

**If it fails:** `/health/db` 500 → `0001_platform.sql` not applied or the console
row missing. `/health/storage` 500 → one of FILES/FUNCTIONS/SITES/BUILDS missing
or not writable (`AVATARS` is not probed). `/health/pubsub` 500 → Durable Object
binding or deploy migration tag. `/v1/health` alone is dependency-free; never
use it as readiness.

**D4.5 — Cron and ledger smoke** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs ORDER BY name;" --yes
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS applied FROM d1_migrations; SELECT max(name) AS last FROM d1_migrations;" --yes
```

**Expected:** every 10-minute task has a `last_success_ms` within two minutes of
the first tick; `last_error` null; migration count equals the release file count.

**If it fails:** `no such table platform_worker_jobs` → `0119_worker_jobs.sql`
missing; every tick logs a failure until applied. A task with `last_error` must
be investigated before traffic stays open: the handler swallows task errors and
returns success (`operations.md` §7.2), so this ledger is the only evidence.

**D4.6 — Storage, queue and Durable Object smoke** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" queues info fullboard-events
"$WR" queues info fullboard-events-dlq
"$WR" queues consumer list fullboard-events
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS pending, min(id) AS oldest FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
```

**Expected:** an active consumer, an existing DLQ, and `pending` at 0 or below
100 and decreasing (the cron drains at most 100/min).

**If it fails:** a missing DLQ fails consumer creation at deploy (Wrangler's
preflight does not check it). A growing backlog means the cron is not publishing;
use the queue pause/resume procedure in `operations.md` §5.5 — never `purge`
unless the D1 outbox can reconstruct every message.

**D4.7 — Ingress, TLS and custom domain** (owner: `OPS`; **blocked: Cloudflare**)

```sh
curl -sS -o /dev/null -w '%{http_code} %{ssl_verify_result}\n' "https://$API_HOST/v1/health"
dig +short "$API_HOST"
grep -E '^(workers_dev|preview_urls)' "$WORKER/wrangler.toml"
```

**Expected:** `200 0` (valid certificate), the host resolving through
Cloudflare, and both flags `false` so no `*.workers.dev` or preview URL exists.

**If it fails:** `000` usually means the certificate is still issuing; retry
after a few minutes. A non-proxied record means the Workers custom domain was
not created. Never add a `workers.dev` route "just to test".

**D4.8 — Mail entitlement** (owner: `OPS`; **blocked: Cloudflare**)

```sh
curl -sS -o /dev/null -w '%{http_code}\n' -X POST "https://$API_HOST/v1/account/recovery" \
  -H 'Content-Type: application/json' -H 'X-Appwrite-Project: console' \
  -d '{"email":"probe@example.com","url":"https://console.example.com/recovery"}'
```

**Expected:** `204` (or `200`) — never `503 general_smtp_disabled`.

**If it fails:** `503` means `AUTH_EMAIL_FROM` is unset, unverified, or Email
Sending is not enabled on the zone (B6). Mail routes and the cron mail senders
stay inert until fixed.

**D4.9 — Console bootstrap and compute entitlement** (owner: `PLAT`; **blocked: Bun**)

```sh
curl -sS -o /dev/null -w '%{http_code}\n' "$CONSOLE_URL"
```

**Expected:** the separately hosted console answers; the first console user is
created with `_APP_CONSOLE_WHITELIST_ROOT=enabled`, then that variable is removed
from `[vars]` and the config redeployed (`keep_vars = false` removes it) so open
root registration is closed again. Functions/Sites deployments execute; a `501
general_service_unavailable` on every deployment means the `worker_loaders`
binding or account allowlist is missing (LIM-44).

**If it fails:** without Bun the console bundle is not built or hosted (LIM-74);
record the waiver. A `501 general_service_unavailable` on Functions/Sites is the
runtime symptom of the missing `worker_loaders` allowlist (LIM-44); record it, do
not retry the deployment. Do not leave `_APP_CONSOLE_WHITELIST_ROOT=enabled` in
production.

**D4.10 — Steady-state watch** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" tail fullboard --format=json > /tmp/opencode/first-15min.ndjson &
sleep 900
kill %1
grep -c '"level":"error"' /tmp/opencode/first-15min.ndjson || true
```

**Expected:** 15 minutes with no repeating `Scheduled task … failed`, no
`Failed to …` loop, and no 5xx storm. Record the count.

**If it fails:** one failing task is triage, a repeating one is a stop. Many HTTP
500s are returned without a log line (`operations.md` §10.1), so also watch the
dashboard 5xx rate.

**D4.11 — Secrets hygiene** (owner: `SEC`; blocked: no)

```sh
"$WR" secret list
shred -u "$SECRETS"
```

**Expected:** the four names present; the local secrets file gone; the values
still in the password manager.

**If it fails:** do not leave the file on disk. Rotating a lost key is not
possible for existing data — `_APP_OPENSSL_KEY_V1` loss is data loss.

---

## Phase 5 — Rollback

**Gate:** every layer has a tested decision and a named owner. **All steps are
blocked on Cloudflare** in this environment; R5.5 also needs an external backup
target.

**R5.1 — Rollback inputs** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" deployments list --name fullboard --json
"$WR" d1 time-travel info PLATFORM --json
```

**Expected:** the previous version id and the current D1 bookmark recorded in the
ticket **before** any post-deploy write. On a first install with no tenants,
record "no data to back up" instead of exporting.

**If it fails:** no bookmark means no point-in-time recovery; stop before writing.

**R5.2 — Code rollback** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" rollback <version-id> --name fullboard --message "incident <id>" --yes
"$WR" deployments status --name fullboard
```

**Expected:** the previous version serves; health routes return 200.

**If it fails:** `rollback` restores code only — not D1, R2, Durable Object
storage or secrets (`operations.md` §9.4). If the previous version is not
schema-compatible, go to R5.3 instead of forcing the rollback.

**R5.3 — Schema and data decision** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" d1 migrations list PLATFORM --remote
# destructive branch only: restores the whole database to that point
"$WR" d1 time-travel restore PLATFORM --timestamp=2026-11-25T00:00:00Z --json
"$WR" d1 migrations list PLATFORM --remote
```

**Expected:** choose one branch of `operations.md` §3.6: bad code with compatible
schema → code rollback; additive migration → keep the schema; destructive
migration → forward fix; bad data within 30 days and a platform-wide restore is
acceptable → Time Travel, then re-apply pending migrations.

**If it fails:** Time Travel restores the **whole** database (every tenant) and
also `d1_migrations`; the schema may be older than the deployed Worker. There is
no per-tenant restore and no down migration.

**R5.4 — Secrets and vars** (owner: `SEC`; **blocked: Cloudflare**)

```sh
"$WR" secret list
grep -A20 '^\[vars\]' "$WORKER/wrangler.toml"
```

**Expected:** the expected secret names exist; `_APP_OPENSSL_KEY_CURRENT` points
at an available version; the var set after rollback is understood.

**If it fails:** secrets are **not** rolled back with the code; re-put the
previous value from the password manager. Vars travel with the deployed version
and `keep_vars = false` deletes vars missing from the config — compare the set
before and after.

**R5.5 — R2 objects** (owner: `OPS`; **blocked: Cloudflare**)

```sh
rclone copyto backup:fullboard-backups/files/<date>/fullboard/files/<key> \
  r2:fullboard-files/fullboard/files/<key> --metadata
```

**Expected:** the object is restored to its exact `object_key` with
`open-ssl-cipher` / `open-ssl-key` / `open-ssl-version` metadata; a download
returns the original bytes.

**If it fails:** never use `wrangler r2 object put` for an encrypted object — it
drops custom metadata and the ciphertext becomes undecryptable. A missing D1 row
also needs restoring; bytes alone return 404.

**R5.6 — Queues, DLQ and outbox** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" queues info fullboard-events
"$WR" queues info fullboard-events-dlq
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT o.id,o.project_id,o.event,o.dispatched_at,
          (SELECT count(*) FROM platform_event_log l WHERE l.outbox_id=o.id) AS logged
   FROM platform_outbox o WHERE o.id=<id>;" --yes
```

**Expected:** backlog draining; a DLQ message inspected before any purge; a
replayed outbox row only when `logged = 0`.

**If it fails:** the DLQ is a parking lot with no consumer and no alarm; the D1
outbox and the cron are the authoritative recovery. Never replay messaging rows
blindly — duplicate mail is a real outcome.

**R5.7 — First-install closure (no predecessor)** (owner: `OPS`; **blocked: Cloudflare**)

```sh
# reviewed config change: empty the routes list, then
"$WR" deploy
curl -sS -o /dev/null -w '%{http_code}\n' "https://$API_HOST/v1/health" || true
```

**Expected:** HTTP ingress closed; DNS/certificate no longer serving the Worker.

**If it fails:** removing the route closes HTTP only — the cron and queue
consumers keep running. To stop them, deploy a reviewed config without
`[triggers]` and without `queues.consumers`, record the change, and restore from
the D1 export. Never delete the D1 database or the R2 buckets as a rollback.

---

## Phase 6 — Observability and retention verification

**Gate:** logs are persisted on the plan, the ledgers are healthy, retention jobs
run, and an external alert path exists. **All steps blocked on Cloudflare** in
this environment.

**O6.1 — Plan and log persistence** (owner: `OPS`; **blocked: Cloudflare**)

```sh
grep -A20 '^\[observability\]' "$WORKER/wrangler.toml"
```

**Expected:** logs and traces `enabled`, `persist = true`, traces
`head_sampling_rate = 0.1`, `redact_query_string = true`; the dashboard shows
retained logs for the deployment. Persistence requires Workers Paid.

**If it fails:** without Paid, only live `wrangler tail` exists; record the gap
and do not claim post-hoc log history.

**O6.2 — Live tail during a cron tick** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" tail fullboard --format=json > /tmp/opencode/tick.ndjson &
sleep 70
kill %1
grep -E 'Scheduled task|Failed to' /tmp/opencode/tick.ndjson || echo NO-ERROR-LINES
```

**Expected:** `NO-ERROR-LINES`, or only explained lines.

**If it fails:** capture the line, the minute and the task name. There are no
request ids or trace ids; record timestamp, route, project and response body
manually.

**O6.3 — Cron ledger and stale tasks** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT name,failures,runs,last_started_ms,last_finished_ms,last_success_ms,last_error
   FROM platform_worker_jobs WHERE failures>0 ORDER BY failures DESC;" --yes
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT name, (CAST(unixepoch('subsec')*1000 AS INTEGER)-last_success_ms)/60000 AS stale_min
   FROM platform_worker_jobs
   WHERE last_success_ms IS NOT NULL
     AND CAST(unixepoch('subsec')*1000 AS INTEGER)-last_success_ms >
       CASE
         WHEN name IN ('deletes.sessions','deletes.file_tokens','database.transactions',
                       'maintenance.outbox','maintenance.refresh_nonces','stats.resources')
           THEN 20*60*1000
         WHEN name = 'mail.backlog' THEN 48*60*60*1000
         ELSE 2*60*60*1000
       END;" --yes
```

**Expected:** both queries return no rows.

**If it fails:** a failed 1-hour task waits for its interval; force the next tick
only after fixing the cause
(`UPDATE platform_worker_jobs SET last_started_ms=0 WHERE name='…'`). The
un-gated sweeps are not in this ledger and only appear in the tail.

**O6.4 — Outbox and queue depth** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" queues info fullboard-events
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS pending, min(id) AS oldest FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
```

**Expected:** empty or near-empty backlog; `pending` below 100 and decreasing;
`platform_event_log` receiving new rows.

**If it fails:** above 100/min sustained, the outbox journal grows faster than
the 7-day sweep and the 72,000 events/day cap (LIM-66). Page the on-call; do not
raise the batch size blindly.

**O6.5 — Retention sweeps** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs
   WHERE name LIKE 'maintenance.%' OR name LIKE 'deletes.%' ORDER BY name;" --yes
grep -E '_APP_MAINTENANCE_RETENTION_' "$WORKER/wrangler.toml" || true
```

**Expected:** every maintenance/delete task has a fresh `last_success_ms` and no
error. Defaults: events 7 days, deliveries 7 days, usage 180 days; abandoned
uploads 7 days (capped at 30). Messages, notifications, reviews, usage gauges and
monitor series have **no** retention (LIM-67/69) — record that as accepted debt,
not as a passing check.

**If it fails:** a stale sweep grows the table it owns. Do not invent an ad-hoc
row-age query; if one is needed, add it to `operations.md` first so the next
operator uses the same statement.

**O6.6 — R2 lifecycle and lock audit** (owner: `OPS`; **blocked: Cloudflare**)

```sh
for b in fullboard-files fullboard-functions fullboard-sites fullboard-builds fullboard-avatars; do
  "$WR" r2 bucket lifecycle list "$b"
done
"$WR" r2 bucket lock list fullboard-files
```

**Expected:** no lifecycle rule expires or transitions the live prefixes
(`fullboard/files/`, `compute-source/`, site/build prefixes); no lock covering
live objects.

**If it fails:** a lifecycle expiry bypasses `platform_storage_gc` and leaves D1
rows pointing at missing objects (404 on download); a lock blocks GC and logs
`Failed to collect deleted file objects` every tick.

**O6.7 — D1 capacity baseline** (owner: `OPS`; **blocked: Cloudflare**)

```sh
"$WR" d1 info fullboard-platform --json
"$WR" d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS applied FROM d1_migrations;" --yes
```

**Expected:** size recorded with headroom against the 10 GB per-database ceiling
(one database for every tenant, LIM-65); migration count matches the release.

**If it fails:** capacity is not increasable. Stop and plan a data-volume
reduction before onboarding tenants.

**O6.8 — External alerting** (owner: `OPS`/`PLAT`; **blocked: Cloudflare**)

```sh
# no repository command: configure in the account's notification channel
```

**Expected:** an external monitor probes `/v1/health/db`, `storage`, `cache` and
`pubsub` every 1–5 minutes; an alert fires on 5xx > 1% for 5 minutes, three
consecutive `/health/db` failures, any `platform_worker_jobs.failures >= 3`, and
outbox `pending > 100` for 10 minutes.

**If it fails:** the repository declares no alert policy, channel or dashboard;
`/v1/health` is dependency-free and always passes, so it is not a monitor.
Record the gap explicitly rather than declaring observability done.

---

## Phase 7 — Post-deploy A/B parity

**Gate:** every registered manifest runs on the same candidate artifact against a
running reference; candidate-only manifests are reported separately; a negative
control proves the comparator detects a difference. **A7.2 and A7.5 are local;
A7.1, A7.3, A7.4, A7.6 and A7.7 are blocked on PHP/Docker.**

**A7.1 — Reference A up** (owner: `QA`; **blocked: PHP/Docker**)

```sh
command -v php composer docker
curl -sS -o /dev/null -w '%{http_code}\n' "http://127.0.0.1:$REF_PORT/v1/health"
```

**Expected:** the reference stack runs natively on the local OS with synthetic
data, loopback ports and at least two tenants.

**If it fails:** no scenario can be attributed to the reference. A local capture
is acceptable only when traceable to `f5ceb0b9…` and covering the required
observations; otherwise mark the scenario blocked.

**A7.2 — Candidate B on the frozen bundle** (owner: `QA`; blocked: no)

```sh
cd "$FB/$WORKER"
"$WR" dev --port "$CAND_PORT" --test-scheduled &
sleep 5
curl -sS "http://127.0.0.1:$CAND_PORT/v1/health"
```

**Expected:** the candidate listens on a loopback port distinct from the
reference and answers 200. Run from the C2 bundle (`$DEPLOY/build` staged into
`build/`) or verify C2 immediately before.

**If it fails:** do not compare against a different build. Restage the frozen
bundle and restart.

**A7.3 — HTTP parity, all registered manifests** (owner: `QA`; **blocked: PHP/Docker**)

```sh
cd "$FB/crates/fullboard/migration"
grep -o 'scenarios/[A-Za-z0-9._-]*\.json' src/parity_http.rs | sort -u > /tmp/opencode/http-manifests.txt
wc -l < /tmp/opencode/http-manifests.txt          # 124 at the last snapshot
while read -r m; do
  "$BIN" parity-http "http://127.0.0.1:$REF_PORT" "http://127.0.0.1:$CAND_PORT" "$m" || exit 1
done < /tmp/opencode/http-manifests.txt
```

**Expected:** exit 0 for every manifest; 3,017 scenarios at the last snapshot
(re-derive). Record per-manifest pass counts.

**If it fails:** a diff is a parity failure, not a flaky test. Capture the
request, both responses and the normalized diff; do not "fix" the manifest to
match the candidate.

**A7.4 — Realtime parity, all registered manifests** (owner: `QA`; **blocked: PHP/Docker**)

```sh
cd "$FB/crates/fullboard/migration"
grep -o 'scenarios/[A-Za-z0-9._-]*\.json' src/parity_realtime.rs | sort -u > /tmp/opencode/realtime-manifests.txt
wc -l < /tmp/opencode/realtime-manifests.txt      # 25 at the last snapshot
while read -r m; do
  "$BIN" parity-realtime "http://127.0.0.1:$REF_PORT" "http://127.0.0.1:$CAND_PORT" "$m" || exit 1
done < /tmp/opencode/realtime-manifests.txt
```

**Expected:** exit 0 for every manifest; 46 scenarios at the last snapshot.

**If it fails:** capture the frame sequence and the close code; realtime divergences
are already recorded in `docs/realtime-protocol.md`.

**A7.5 — Candidate-only manifests, reported separately** (owner: `QA`; blocked: no)

```sh
crates/fullboard/migration/run-local-campaign.sh "$CAND/build" /tmp/opencode/candidate-only \
  --only database-spatial-proof,storage-compression-proof

cd "$FB/crates/fullboard/migration"
for m in scenarios/realtime-admin-impersonation-proof.json \
         scenarios/realtime-relationship-peer-events.json \
         scenarios/realtime-console-tail-proof.json \
         scenarios/realtime-frame-limits-proof.json \
         scenarios/realtime-minimum-factors-proof.json \
         scenarios/realtime-presence-release-proof.json \
         scenarios/realtime-subscription-limits-proof.json; do
  "$BIN" realtime-proof "http://127.0.0.1:$CAND_PORT" "$m" || true
done
```

**Expected:** results recorded in a **candidate-only** section (9 manifests /
55 scenarios at the last snapshot). They are not parity evidence until registered
in `parity_http.rs` / `parity_realtime.rs`.

**If it fails:** a failure is a candidate defect; a pass still does not count as
parity. Never merge candidate-only results into the parity total.

**A7.6 — Negative control and determinism** (owner: `QA`; **blocked: PHP/Docker**)

```sh
cd "$FB/crates/fullboard/migration"
jq '(.scenarios[] | select(.id=="health_http") | .expected_status) = 201' \
  scenarios/health.json > /tmp/opencode/negative-health.json
"$BIN" parity-http "http://127.0.0.1:$REF_PORT" "http://127.0.0.1:$CAND_PORT" \
  /tmp/opencode/negative-health.json; echo "exit=$?"   # must be non-zero
```

**Expected:** non-zero exit, naming `health_http`. If the injected difference
passes, the comparator is not comparing and the whole campaign is void.
Also confirm: fixed clock, synthetic fixtures, at least two tenants, and only the
documented non-deterministic fields normalized.

**If it fails:** stop the campaign and fix the comparator before trusting any
green result.

**A7.7 — Parity report and release decision** (owner: `DOC`/`REL`; **blocked: PHP/Docker**)

```sh
# write the report from the campaign output; no repository command
```

**Expected:** a report per scenario: passed / failed / blocked / not proven, with
the C2 manifest hash and the reference commit. Publication is authorised only if
every required contract has a verified destination and every required scenario
passes on the same candidate. A skipped test, an insufficient local substitute or
an incompatible runtime forbids claiming full parity (RFC §3 "Décision finale").

**If it fails:** publish the blocked list, not a green summary. Archive the
report next to the manifest.

---

## Definition of done

Route-level and registry claims are **not** behavioural parity. Each objective
maps to its owner document; the "state" column is what that document supports at
its snapshot, re-derived by the step in the last column.

| Objective | Target | Evidence document | State at 2026-11-25 | Verified by |
|---|---|---|---|---|
| HTTP routes | 851 / 851 reference declarations dispatched with a handler | `docs/final-gaps.md` §1 | Met at **route level only** | P0.8 `contracts`, re-read `final-gaps` |
| SDK methods | 789 / 789 locked methods routed; 0 missing normal, 14 partial, 44 preview | `docs/sdk-api-coverage.md` | Met (14 partial are SMTP/LDAP/template) | P0.8 `files`, re-read `sdk-api-coverage` |
| Console API | 1,011 / 1,011 in-scope call sites served; 554 Cloud-only | `docs/console-api-coverage.md` | Met statically; UI not built | P0.8 `files`, re-read `console-api-coverage`; L2.8 waiver |
| Worker modules / registry | 23 module directories; 1,510 contracts classified | `docs/registry-final.md` | Recorded (504 / 336 / 570 / 91 / 8 / 1); not parity | P0.8 `contracts` |
| E2E inventory | 158 manifests / 3,118 scenarios; 149 registered / 3,063; 9 candidate / 55 | `docs/e2e-coverage.md` | Inventory met; **never run against PHP** | L2.1, A7.3, A7.4 |
| Proof batches | 17 recorded batches + a green automated campaign on a frozen candidate | `docs/migration-status.md`, `docs/local-campaign.md`, RFC status block | 17 recorded candidate-side; campaign last ran on a moving tree | F1.4, L2.3, L2.4 |
| Security | No open Critical; no unaccepted High (16 fixed, 2 partial, 2 open) | `docs/security-verification.md` | #4 partially fixed (High, conditional), #10 open (Medium), #17 partial, #18 open (Low) | L2.5 + `SEC` sign-off |
| Deployment config | Blockers B1–B8 closed; ingress, real ids, secrets | `docs/deployment.md` §1, §16 | **Not met** (local-only config, no account) | C3.5–C3.9 |
| Provisioning | `--check` ready; `--apply` run twice, resources and deploy verified | `docs/provisioning.md` §4–§5 | **Not met** (`--apply` never run) | C3.3–C3.5, D4.2 |
| Operations | Health, backup, restore, queue replay, rollback, rotation exercised | `docs/operations.md` | Procedure met; **unexercised** | D4.4–D4.10, R5, O6 |
| Known limitations | 103 rows registered and accepted or closed with a source + proof | `docs/known-limitations.md` | 88 product/runtime + 15 Cloud-only registered | `REL` acceptance in the ticket |
| A/B parity | Every registered manifest passes on the same candidate against reference A | RFC §3; `docs/e2e-coverage.md` | **Not met** (no PHP/Docker, no campaign report) | Phase 7 |
| Release documentation | This checklist, the final report, the parity report and the deploy record archived with hashes | `docs/final-report.md`, this file | Checklist written; parity report absent | `DOC` archive |

**Sign-off.** The release is done when every row above is met or has a written
waiver, `SEC` has signed the security row, and the deploy record contains the C2
manifest hash, the version id and the parity report hash.

## Blocked register

37 of the 64 steps are blocked in this environment. A blocked step is not a
failed step, but it is not evidence either.

| Cause | Steps | Count | Unblocks with |
|---|---|---|---|
| **Cloudflare credentials/resources** | C3.1, C3.3, C3.4, C3.5, C3.7, C3.9, D4.2–D4.8, D4.10, R5.1–R5.7, O6.1–O6.8 | 29 | `CLOUDFLARE_ACCOUNT_ID` + scoped `CLOUDFLARE_API_TOKEN`, Workers Paid, Email Sending + verified sender, `worker_loaders` allowlist, an active zone for `$API_HOST` |
| **PHP / Composer / Docker** | L2.7, A7.1, A7.3, A7.4, A7.6, A7.7 | 6 | A host with the reference Appwrite stack, its databases, and a loopback port for reference A (RFC §3) |
| **Bun** | L2.8, D4.9 | 2 | Bun + network dependencies; `bun install`, `check`, `build`, `e2e`, then host `apps/console` and set `_APP_CONSOLE_URL` |

Measured on this machine for this document: `php`, `composer`, `docker` and
`bun` are absent; `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` are unset;
`rustc 1.99.1`, `worker-build 0.8.7`, Node 24 and Wrangler 4.166.0 are present.

## Step count

| Phase | Steps | Runnable here | Blocked |
|---|---:|---:|---:|
| 0 — Pre-flight | 9 | 9 | 0 |
| 1 — Candidate freeze | 5 | 5 | 0 |
| 2 — Local campaign | 8 | 6 | 2 |
| 3 — Provisioning | 9 | 3 | 6 |
| 4 — First deploy and smoke | 11 | 2 | 9 |
| 5 — Rollback | 7 | 0 | 7 |
| 6 — Observability and retention | 8 | 0 | 8 |
| 7 — Post-deploy parity | 7 | 2 | 5 |
| **Total** | **64** | **27** | **37** |

## Release decision

Ship only when all of the following hold:

1. Every `Blocked: no` step passed on the candidate being deployed.
2. Every blocked step has a named waiver with its limitation ID in the ticket, or
   it passed on an environment that unblocked it.
3. `verify-candidate "$DEPLOY" "$MAN2"` passed immediately before the upload
   (D4.1), and the C1→C2 delta was exactly `wrangler.toml` (C3.8).
4. The parity report exists, or the release explicitly claims **no parity** and
   cites the blocked manifests. A green local campaign is not parity.
5. `SEC` signed the security row; no Critical or High finding is left with a
   failing or missing proof.
6. The deploy record, the C2 manifest and the parity report are archived together.

Otherwise: close traffic (R5.7), keep the previous version, and publish the
blocked list.

