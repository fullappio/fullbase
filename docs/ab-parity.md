# A/B parity campaign

`crates/fullboard/migration/run-ab-parity.sh` boots the frozen PHP reference,
boots the Rust Worker candidate, seeds both from one shared fixture plan, runs
`fullboard-migration parity-http` for every registered HTTP manifest, writes a
JSON and Markdown diff report, and tears everything down.

**Status: executed locally on 2026-11-26.** The reference stack, candidate
Worker and seeded comparison run. A project/team/user seed plan passes
`http-origins.json` 37/37 and `users-impersonation.json`; the full 124-manifest
run is recorded in §9. Seeded parity for the remaining suites is incomplete
because their databases, records, storage objects, compute resources and a few
synthetic projects are not loaded by the reference adapter yet. Nothing is
deployed and no remote parity is claimed.

The candidate-only proof campaign is separate; see
[`local-campaign.md`](local-campaign.md). This document covers only the
reference-versus-candidate HTTP comparison required by
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) §3.

## 1. What the runner does

Managed mode (the default):

1. **Preflight.** Validate every input, the reference checkout revision, the
   compose configuration, the pinned Wrangler, the candidate `.dev.vars`, the
   seed plan and all 124 registered HTTP manifest files. Refuse to continue on
   any missing item. Nothing is booted.
2. **Shared seed plan.** Write one resolved `importer:fixture` plan into the
   evidence directory.
3. **Reference.** `docker compose` starts the Appwrite checkout at the frozen
   commit with the `separate` profile, an isolated compose project, and loopback
   ports. The runner polls `/v1/health/version` and `/v1/health/db` until both
   answer `200`.
4. **Candidate.** Apply the D1 migrations to a fresh candidate state, import
   every seed-plan entry with `fullboard-migration`, then start
   `wrangler dev --local` on the candidate port. The runner polls the same two
   health routes.
5. **Reference seed.** Run the reference-side importer once with the exact same
   plan and fixture directory (see [Seeding](#6-seeding)).
6. **Compare.** Run one `parity-http` process per registered manifest against
   the two origins, capturing its JSONL records, stderr and exit status.
7. **Report.** Write `report.json` and `report.md` into the output directory.
8. **Teardown.** Stop `wrangler dev`, then
   `docker compose down -v --remove-orphans` for the isolated compose project.
   Teardown also runs after a failure or a signal.

Compare-only mode (`--reference-url` and `--candidate-url`) skips boot, seed and
teardown. It is for an already running, already seeded pair.

## 2. Prerequisites

Managed mode requires all of the following. `--check` prints one line per item
and lists exactly what is missing.

| Prerequisite | Why |
|---|---|
| Bash 4.4+, GNU coreutils, `jq`, `curl` | Runner mechanics and the report |
| Docker Engine with the Compose plugin (or `docker-compose`), daemon reachable | Boots the PHP reference |
| PHP 8.5+ and Composer on the host | RFC reference stack audit; `--check` requires their presence |
| Git | Verifies the checkout HEAD against the frozen commit |
| Appwrite checkout at `f5ceb0b92ad128b13f81110b85f63d044d426654` | The reference sources and compose files |
| `FULLBOARD_PARITY_OPENSSL_KEY` | The same base64 key on both sides; the reference `.env` is overridden with it, and the candidate `.dev.vars` must match |
| `target/debug/fullboard-migration` | Candidate importers and `parity-http` |
| Wrangler at `crates/fullboard/worker/node_modules/.bin/wrangler`, matching `package.json` | Boots and seeds the candidate |
| `crates/fullboard/worker/.dev.vars` | Candidate secrets, including the parity key |
| A reference seed command | Loads the shared plan into the reference (see [Seeding](#6-seeding)); not needed with `--skip-seed` |
| Free loopback ports | Reference HTTP (default `8080`), candidate HTTP (`8787`), reference MQTT (`9883`) and MQTT WebSocket (`9084`) |

Compare-only mode only requires `jq`, `curl`, the migration binary, valid
`http://127.0.0.1:<port>` origins, healthy endpoints and an empty output
directory. It does not require Docker or PHP.

### Reference checkout

The reference source is the Appwrite commit named in the RFC. A detached Git
worktree of this repository is the simplest way to obtain it without disturbing
the migration branch:

```sh
git worktree add --detach /path/to/appwrite-reference \
  f5ceb0b92ad128b13f81110b85f63d044d426654
```

The checkout must contain `docker-compose.yml`, `docker-compose.separate.yml`,
`.env`, `composer.json`, `app/init.php` and `src/Appwrite/`. `.env` is tracked at
that commit; the runner does not edit it. The reference HEAD is verified against
the frozen commit and the run fails if it differs. A dirty checkout produces a
warning because the evidence would not match the frozen tree.

### Ports and endpoints

`parity-http` accepts only numeric loopback origins with an explicit port and
refuses equal origins. The runner builds:

| Purpose | Default | Override |
|---|---|---|
| Reference HTTP API | `http://127.0.0.1:8080` | `--reference-port` or `FULLBOARD_PARITY_REFERENCE_PORT` |
| Reference HTTPS (compose publish only) | `8081` | reference port + 1 |
| Reference MQTT | `9883` | `FULLBOARD_PARITY_MQTT_PORT` |
| Reference MQTT WebSocket | `9084` | `FULLBOARD_PARITY_MQTT_WSS_PORT` |
| Candidate HTTP API | `http://127.0.0.1:8787` | `--candidate-port` or `FULLBOARD_PARITY_CANDIDATE_PORT` |

The MQTT host ports are moved away from the standard `8883`/`8084` so a
developer Appwrite stack on the machine does not collide with the campaign.
HTTP parity does not exercise MQTT, but the reference containers publish the
ports.

## 3. Inputs

| Input | Default | Notes |
|---|---|---|
| `--out DIR` | none | Required to run. Must be absent or empty unless `--force`. Holds all evidence. |
| `--reference-dir DIR` | `$FULLBOARD_REFERENCE_DIR`, else `<repo>/../appwrite-reference` | Appwrite checkout at the frozen commit |
| `--compose-file FILE` | `<reference>/docker-compose.yml` | Relative paths resolve inside the checkout |
| `--compose-profile NAME` | `separate` | `separate` adds `docker-compose.separate.yml` and `--profile separate`; `default` uses the combined worker/scheduler |
| `--compose-project NAME` | `fullboard-parity` | Isolates containers and volumes from every other stack |
| `--seed-plan FILE` | generated | `importer:fixture` per line; fixtures resolve under `crates/fullboard/migration/fixtures` |
| `--reference-seed-command FILE` | shipped `seed-reference.sh` | Executable reference importer; required unless `--skip-seed` |
| `--reference-env NAME` | `development` | Reference `_APP_ENV`. Development keeps the mock providers and the mock breach validator; its `file`/`line`/`trace` error diagnostics are excluded from body comparison. Production removes those routes. |
| `--candidate-state DIR` | `<out>/candidate-state` | D1/R2 state; reset before migrations |
| `--only NAME[,NAME...]` | all 124 registered HTTP manifests | Filename or unique stem; repeatable |
| `--partitions FILE` | off | Run the manifests in the groups of FILE, each against a fresh state on both sides, and merge them into one report (see [Partitioned runs](#partitioned-runs)). Managed mode only |
| `--reference-reset MODE` | `reseed` | With `--partitions`: `reseed` brings the reference down with its volumes, up again and reseeds it; `snapshot` seeds once and restores fingerprint-verified volume copies |
| `--skip-candidate-build` | off | Serve the bundle already in `crates/fullboard/worker/build` instead of running the `wrangler.toml` `[build]` command at boot; `--check` warns when a source file is newer than the bundle |
| `--fail-fast` | off | Stop after the first failing manifest; remaining manifests are reported as not run |
| `--manifest-timeout S` | `1800` | Per-manifest wall clock |
| `--health-timeout S` | `300` | Budget per side for `/v1/health/version` + `/v1/health/db` |
| `--keep-reference`, `--keep-candidate` | off | Debug escape only; skips the matching teardown |

`FULLBOARD_PARITY_OPENSSL_KEY` is read from the environment, never from argv, so
it does not appear in shell history. It must decode to at least 16 bytes. The
candidate `.dev.vars` is read and compared to it without printing either value.
`FULLBOARD_PARITY_REFERENCE_EMAIL` and `FULLBOARD_PARITY_REFERENCE_PASSWORD` are
forwarded to the reference importer when set.

## 4. Commands

All commands run from the repository root. The script is executable.

```sh
# Inventory: registered HTTP manifests only. No state, no checks.
crates/fullboard/migration/run-ab-parity.sh --list

# Validate every managed-mode prerequisite. Boots nothing.
crates/fullboard/migration/run-ab-parity.sh --check

# Validate a specific checkout and port pair.
crates/fullboard/migration/run-ab-parity.sh --check \
  --reference-dir /srv/appwrite-reference \
  --reference-port 18080 --candidate-port 18787

# Print every ordered command with the configured values. Boots nothing.
crates/fullboard/migration/run-ab-parity.sh --dry-run \
  --out /tmp/ab-parity-2026-11-25 --reference-dir /srv/appwrite-reference

# Managed campaign, fail-closed on the first missing prerequisite.
FULLBOARD_PARITY_OPENSSL_KEY=... \
crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/ab-parity-2026-11-25 \
  --reference-dir /srv/appwrite-reference \
  --reference-seed-command /srv/parity/seed-reference

# One manifest while iterating.
FULLBOARD_PARITY_OPENSSL_KEY=... \
crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/ab-graphql --only graphql.json --fail-fast \
  --reference-dir /srv/appwrite-reference \
  --reference-seed-command /srv/parity/seed-reference

# Every manifest in its conflict-free group, each group on a fresh state.
FULLBOARD_PARITY_OPENSSL_KEY=... \
crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/ab-partitioned \
  --partitions crates/fullboard/migration/ab-partitions.json \
  --reference-reset snapshot \
  --reference-dir /srv/appwrite-reference \
  --seed-plan /srv/parity/final.plan

# Compare two already running, already seeded systems.
crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/ab-existing \
  --reference-url http://127.0.0.1:8080 \
  --candidate-url http://127.0.0.1:8787

# An explicit per-suite plan instead of the default project plan.
FULLBOARD_PARITY_OPENSSL_KEY=... \
crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/ab-teams --only teams.json \
  --seed-plan /srv/parity/teams.plan \
  --reference-dir /srv/appwrite-reference \
  --reference-seed-command /srv/parity/seed-reference
```

`--dry-run` prints the compose command, the health polls, every candidate
importer and D1 command, the reference importer invocation, the `wrangler dev`
command, all 124 (or the selected) `parity-http` commands, the report step and
the teardown commands. It does not validate anything; run `--check` for that.

## 5. Reference boot

The compose command is equivalent to:

```sh
cd /path/to/appwrite-reference
_APP_HTTP_PORT=8080 _APP_HTTPS_PORT=8081 \
_APP_MQTT_PORT=9883 _APP_MQTT_WSS_PORT=9084 \
_APP_DOMAIN=127.0.0.1 _APP_CONSOLE_DOMAIN=127.0.0.1 \
_APP_CONSOLE_URL=http://127.0.0.1:8080/console \
_APP_OPTIONS_FORCE_HTTPS=disabled _APP_OPTIONS_ROUTER_FORCE_HTTPS=disabled \
_APP_ENV=development _APP_EDITION=self-hosted \
_APP_OPENSSL_KEY_V1="$FULLBOARD_PARITY_OPENSSL_KEY" _APP_OPENSSL_KEY_CURRENT=1 \
docker compose \
  --project-name fullboard-parity \
  --env-file /path/to/appwrite-reference/.env \
  -f docker-compose.yml -f docker-compose.separate.yml \
  -f <out>/compose.client-address.yml \
  --profile separate up -d --remove-orphans
```

`<out>/compose.client-address.yml` is generated by the runner; see
[Client address and geolocation](#client-address-and-geolocation).

`--project-name fullboard-parity` isolates the containers and volumes; teardown
uses `down -v --remove-orphans` on that project only. The `.env` tracked by the
reference supplies the remaining configuration; the process environment wins
over it for the variables above.

Health is ready when both routes answer `200`:

```sh
curl -fsS http://127.0.0.1:8080/v1/health/version
curl -fsS http://127.0.0.1:8080/v1/health/db
```

The poll is every 2 seconds for up to `--health-timeout` (300 by default).
Failure dumps `reference.log` and `reference-health.log` and writes a blocked
report.

The candidate is booted from `crates/fullboard/worker` with:

```sh
CLOUDFLARE_CF_FETCH_PATH=<out>/candidate-cf.json \
wrangler dev --local --ip 127.0.0.1 --port 8787 \
  --persist-to <out>/candidate-state --test-scheduled \
  --show-interactive-dev-session false \
  --env-file .dev.vars --env-file <tmp>/candidate-mock.env \
  --var _APP_ENV:development --var _APP_DOMAIN:127.0.0.1 \
  --var _APP_CONSOLE_DOMAIN:127.0.0.1 --var _APP_MIGRATION_HOST:localhost \
  --var _APP_CONSOLE_URL:http://127.0.0.1:8787 \
  --var _APP_OPTIONS_FORCE_HTTPS:disabled --var _APP_OPTIONS_ABUSE:disabled
```

Both sides run with `_APP_ENV=development` so the mock and OAuth fixture routes
are available to both. The candidate `.dev.vars` must set the parity key and
should not override `_APP_DOMAIN` with a value that contradicts the loopback
origins.

### Client address and geolocation

Every scenario request leaves the comparator from `127.0.0.1`. Session, token
and locale models report the address and country each side derives from that
peer (`ip`, `countryCode`, `countryName`), and none of the manifests normalizes
them. Without equalisation the two stacks disagree for reasons that belong to
the local harness, not to either implementation:

| Side | Default local path | Recorded before | Recorded with the runner |
|---|---|---|---|
| Reference | comparator → Docker published port (NAT/docker-proxy, source rewritten to the bridge gateway) → Traefik → Appwrite; `Request::getIP()` returns the X-Forwarded-For hop Traefik saw | `ip` `172.18.0.1`, `countryCode` `--` | `ip` `127.0.0.1`, `countryCode` `--` |
| Candidate | comparator → Miniflare, which sets `CF-Connecting-IP` from the socket and fills `request.cf` from a cached copy of the host's real Cloudflare geolocation | `ip` `127.0.0.1`, `countryCode` from the host's cached `cf.json` (`ch` on the campaign host) | `ip` `127.0.0.1`, `countryCode` `--` |

The runner removes both artefacts and leaves each implementation untouched:

- **Reference.** It derives `<out>/compose.client-address.yml` from
  `docker compose config`: only the `traefik` service changes. It joins the
  host network, loses its published ports and bridge networks, and each
  `--entrypoints.<name>.address=:<port>` becomes `127.0.0.1:<published port>`.
  Traefik therefore sees the real peer and appends it to X-Forwarded-For.
  Appwrite receives the connection from its bridge address, which the default
  `_APP_TRUSTED_PROXIES` (`127.0.0.1,::1,10.0.0.0/8,100.64.0.0/10,172.16.0.0/12,192.168.0.0/16`)
  already trusts, so the frozen `Request::getIP()` returns that header value.
  No reference file or variable changes. `_APP_TRUSTED_PROXIES` alone cannot
  do this: it only chooses among the addresses on the chain, and with Docker
  NAT `127.0.0.1` is never on it.
- **Candidate.** `CLOUDFLARE_CF_FETCH_PATH=<out>/candidate-cf.json` gives
  Miniflare a `request.cf` template with edge connection fields and no client
  geolocation, so the Worker's existing "unknown country" path answers `--`.

Why this is equalisation rather than a behaviour change: both implementations
still compute `ip` and the country from the connection exactly as their code
does; the harness only stops inserting a NAT hop on one side and a real
geolocation of the developer machine on the other. A production deployment
has neither artefact: Cloudflare's edge sets `CF-Connecting-IP` and `cf.country`
from the real client, and an Appwrite deployment behind a trusted proxy
resolves the forwarded client. Scenario requests, headers, expectations and
normalization are unchanged; no `/ip` or country pointer is normalized.
`--check` validates the generated overlay with `docker compose config`.

Observed on 2026-11-26 with the `final.plan` seed and the same bundle: before,
`POST /v1/users/{id}/sessions` differed at `/ip, /countryCode, /countryName` and
the scenarios that capture its secret were blocked (teams 12, session-jwt 6,
users 1). With the runner change both sides answered `127.0.0.1` / `--` /
`Unknown` for sessions and `GET /v1/locale`; no `/ip` or country difference
remained in teams, session-jwt, users, presences or account-devices, and the
blocked counts fell to teams 0, session-jwt 4, users 0. The newly executed
scenarios expose differences of their own; they are not part of this change.

Two settings mirror what the reference already has. The reference `.env` sets
`_APP_OPTIONS_ABUSE=disabled`, so the candidate gets the same value; otherwise
the candidate alone answers `429` once a manifest family repeats one route (the
62 OAuth2 start scenarios hit the same endpoint). The reference signs its mock
OIDC id-tokens with a key it generates on first use; the candidate reads that
key from `_APP_MOCK_OIDC_PRIVATE_JWK` and answers `404` on the id-token, JWKS
and native-audience mock routes without it. The runner generates a throwaway
RSA JWK per run with Node into its private temporary directory, which is
removed at teardown, and passes it with `--env-file`. Because `--env-file`
replaces Wrangler's implicit `.dev.vars` loading, `.dev.vars` is passed
explicitly first.

`wrangler dev` runs the `[build]` command from `wrangler.toml`, so the
candidate is always rebuilt from the checkout the runner lives in. A checkout
without a warm `target/` needs a longer `--health-timeout` for the first run,
or a prior `worker-build`. Do not symlink another checkout's `build/` output
into it: the build writes through the links.

## 6. Seeding

Seeding is one resolved plan applied to both sides. A plan line is
`<importer>:<fixture-file>`:

```text
projects-sql:graphql-projects.jsonl
users-sql:graphql-users.jsonl
teams-sql:teams-teams.jsonl
```

Blank lines and `#` comments are ignored. Fixtures resolve under
`crates/fullboard/migration/fixtures`; absolute paths and `..` are refused. The
candidate side runs the named importer with the parity key, writes its SQL, and
applies it with `wrangler d1 execute --local --persist-to <state>`. The resolved
plan is copied to `<out>/seed-plan.txt`, hashed into the report, and handed to
the reference importer unchanged.

The default plan imports every importable `*-projects.jsonl` fixture (66 at the
time of writing), excluding `project-oauth2-projects.jsonl`: its second project
carries an envelope sealed with the synthetic historical key
`fullboard-parity-oauth2-v1`, which a campaign keyed with the parity key cannot
open. `project-oauth2-campaign-projects.jsonl` carries the same two projects
with the settings in clear and deterministic key metadata, and is imported
instead. This
creates every synthetic project, project key and project policy used by the
manifests. It deliberately does **not** import users, teams, databases,
collections, records, storage or messaging rows: those are per-suite profiles.
Use `--seed-plan` for a suite that needs them.

Several fixtures define the same project ID with different key sets
(`parity-proxy-a`, `parity-catalog-red`, `parity-compute-a/b`). Applying those
files in sequence leaves only the last fixture's keys, because both the D1
importer and the reference adapter reconcile each project's keys to the file
being applied. A seeded campaign that covers several suites should therefore
use a merged project fixture. `fixtures/campaign-projects.json` is generated
by `fixtures/merge-project-fixtures.mjs` from the current `*-projects.jsonl`
files by unioning keys (scopes merged by secret), platforms, services,
protocols, labels and auth settings; it is not matched by the default plan's
`*-projects.jsonl` glob. It also merges the two singular OAuth2 start fixtures,
`oauth2-provider-project.jsonl` (`parity-oauth-wire`, `-custom`, `-private`,
`-oidc-discovery`) and `oauth2-fixed-project.jsonl` (`parity-oauth-fixed`). A
platform without a `type` is written as `web`, the default `seed-reference.php`
already applies; the D1 importer would otherwise store an empty type that the
candidate's registered-hosts view ignores, and every redirect URL check on
those projects would fail on the candidate only.

`--check` runs every default/custom importer against its fixture with the
parity key (in memory, no D1 write) and fails if an importer rejects a fixture.

### Reference importer

`crates/fullboard/migration/seed-reference.sh`, with
`crates/fullboard/migration/seed-reference.php`, is the shipped reference
adapter. The shell wrapper:

1. refuses a checkout whose HEAD differs from `PARITY_REFERENCE_COMMIT`;
2. finds the running `appwrite` container by compose project and service labels;
3. compares only the SHA-256 of `PARITY_OPENSSL_KEY_V1` with the container's
   copy and refuses a mismatch;
4. rejects any importer other than the supported set before writing;
5. stages the plan and only the fixtures it names, plus the `blob` of every
   storage `file` record, then copies them and the PHP loader into the
   container.

The PHP loader runs under `Swoole\Coroutine\run` after `app/init.php`, like
`app/cli.php`. It opens the platform database through the same
`databaseFactory` the API uses, disables authorization, and enables
`setPreserveDates(true)` so fixture `$createdAt`/`$updatedAt` survive the
import. Supported importers:

| Importer | What it creates |
|---|---|
| `projects-sql` | `projects` document, project namespace and metadata collections, audit collection, platforms, keys (fixed fixture secret, encrypted by the reference filter), project policy |
| `teams-sql` | project or console teams with the fixture preference, labels and dates |
| `storage-sql` | buckets (the `buckets` document and its `bucket_<sequence>` collection with the bucket permissions and file-security flag, as `Storage/Http/Buckets/Create.php`), completed plaintext files (bytes written to the project's storage device at the path `Files/Create.php` computes, document with the fixture sequence, dates, permissions, signature, MIME type, sizes and chunk counts) and file resource tokens (fresh secret, since fixtures carry none and the manifests normalise `/secret`) |
| `users-sql` | project or console users with reference permissions (`read("any")` plus the user's update/delete roles), password hash fields, sessions, tokens, memberships, identities, targets, authenticators and challenges; child secrets are unwrapped from historical Appwrite envelopes and re-encrypted by the current filter. Each child gets the permissions the reference API writes (owner read/update/delete; for a membership `read("any")` plus owner and team-owner update/delete) unless the fixture sets `$permissions`: account routes delete tokens and sessions and list identities without skipping authorization, so a child without them fails with `user_unauthorized` or reads as empty |
| `databases-sql`, `collections-sql`, `records-sql` | database, collection, attribute and index metadata with the fixture sequences, the physical collections, relationships and documents (`seed_database`, `seed_collection`, `seed_record`) |
| `compute-sql` | functions and sites in the project database with the fixture sequence and dates, the reference response-model default for every absent field (the rule the candidate importer applies), the active and latest deployment links and screenshots exactly as the fixture states them (nothing is inferred from the deployment list), the function's platform `schedules` row, their deployments (`read("any")`, build metadata and status as exported) and their variables (`value` re-encrypted by the `encrypt` filter, the reference team/project permissions) |
| `rules-sql` | platform `rules` documents with the fixture `$sequence`, ID, domain, type, trigger, redirect, owner and deployment link, their `certificates` row and `ruleRecords` DNS checks |
| `vcs-sql` | VCS installations in the platform `installations` collection (services loader, project scope) |
| `site-logs-sql`, `function-executions-sql` | historical site logs and function executions through `Appwrite\Execution\Store` (ClickHouse), with the stored resource and deployment sequences |

`projects-sql` also writes a project's `variables` (`resourceType` `project`).
`fixtures/merge-project-fixtures.mjs` unions them by `$id` into
`campaign-projects.json`, except those of `runtime-metadata-projects.jsonl`,
whose `APPWRITE_FUNCTION_PROJECT_ID` shadow variable would change the list that
`project-variables.json` asserts.

`compute-sql` and `rules-sql` write metadata only. No build runs and no source
or build archive is written to the reference device, so a scenario that
executes a function, serves a site through its domain or downloads a
deployment archive cannot pass on the reference from this seed; that is a
reference-seeder limit, not a candidate result. Since §18, `ab-programs.json` gives
those deployments real artifacts per partition on both sides (reference builds through
the jobs-service); see §18 for what remains a limit. Further rules:

- A rule belongs to the reference project's own sequence: the fixture's
  `projectInternalId` is the source instance's value and the reference assigns
  project sequences itself. A rule's `deploymentInternalId` and
  `deploymentResourceInternalId` must equal the sequence the compute seeder
  stored for that deployment and resource, or the seed fails. A rule that names
  a deployment absent from the plan keeps the fixture link unchanged.
- `edgeRoutingEnabled` is a candidate routing switch with no reference column
  and is ignored; a `cloudflareHostnameId` is refused.
- A deployment whose fixture `$sequence` is already used by another deployment
  of the same project (`proxy-compute.jsonl` gives `catalog-site-live` and
  `catalog-function-live` both `921`) cannot be stored as written. The loader
  logs a warning and lets the reference assign the sequence; the API does not
  expose deployment sequences. Every other sequence conflict fails the seed.
- Several compute fixtures redefine the same project resources with different
  fields (`compute-catalog.jsonl`, `compute-activation.jsonl` and
  `deployment-mutations-compute.jsonl` for `parity-compute-a/b`;
  `compute-variable-resources.jsonl`, `project-variable-resources.jsonl`,
  `worker-runtime-compute.jsonl` and `runtime-key-compute.jsonl` for
  `parity-proxy-a/b`). Plan only one of each group: the superset
  `deployment-mutations-compute.jsonl` and `project-variable-resources.jsonl`.
| `transactions-sql` | a `transactions` document (status, operation count, `expiresAt`, type; a missing type takes the `legacy` default) and its `transactionLogs`, resolved to the database and collection sequences; only `create` logs (`seed_transaction`) |
| `devices-sql` | account-switching `devices` documents with the fixture SHA-256 secret digest; loaded after users, it links each session naming the device by `deviceId` through `deviceInternalId` and sets the active session only when exactly one session of that device has the fixture's `activeSessionId` |
| `presences-sql` | project `presenceLogs` documents, loaded after users: each row resolves its owner's `userInternalId` (the user must be loaded) and stores `permissionsHash` as `md5(json_encode($permissions))`, like `Presences\State::setPermissions`; an empty `metadata` becomes an object |
| `messaging-sql` | `providers`, `topics`, `subscribers`, `messages` and `pushLedger` documents (`seed_messaging`), loaded after users; the fixture sequence only orders the inserts, subscribers resolve their topic, target and user sequences, and topic totals are recounted from the subscribers; delivery plans are refused |
| `alerts-sql`, `migrations-sql`, `videos-sql`, `notifications-sql`, `reviews-sql` | monitors and their alerts, migration jobs, videos, console notifications, review installations, repositories, reviews with findings and events, learnings, and advisor reports with insights (`seed_services`), loaded after users and storage; platform documents (monitors, alerts, notifications, installations, repositories, reports, insights) get the project, team and resource internal ids of the loaded documents, and the database assigns every sequence. Usage events are not loaded: the reference records them in its usage backend, alongside its own request metrics |

Sessions are stored with the fixture's SHA-256 digest, exactly like a reference
session, so the synthetic cookie secrets in the manifests verify. Memberships
resolve the team sequence before creating the link. Every project record must
appear before its teams and users; the loader groups the plan by importer and
fails on an unknown project rather than skipping it.

Storage fixtures are loaded after users in dependency order (buckets, files,
then tokens) whatever their order in the plan. A file record's `blob` is a path
relative to `crates/fullboard/migration`, the directory the runner executes
importers from; it must resolve to a regular file inside the repository and is
staged by the SHA-256 of the `blob` string. The loader refuses, rather than
approximates, anything the reference cannot store as the fixture states:
encrypted files (the reference keeps its own segmented cipher key in the file
metadata), compressed files, multi-chunk files (the local device signs a
chunked plaintext file with the whole-file MD5, not the multipart signature),
multipart `part` records, object custom metadata, a non-zero bucket
`totalSize`, a blob whose size or MD5 differs from the record, and a token whose
`resourceInternalId` does not match the loaded bucket and file sequences. A
fixture `key` that differs from `folder + name` is loaded with a warning,
because the reference derives `key` and cannot store it.

On the candidate, a `storage-sql` entry is applied as SQL and then expanded with
`storage-objects`; each listed object is written to the local `FILES` R2 bucket
with `wrangler r2 object put --local`, read back and checked against its size
and SHA-256. An object that needs R2 custom metadata (the encryption envelope)
blocks the seed, because `wrangler r2 object put` cannot write it.
Databases, collections and records keep the fixture `$sequence`
(`setPreserveSequence`). On PostgreSQL `$sequence` is the identity column
`_id`, and an explicit insert does not advance its sequence, so the first row
the API created afterwards drew `1`, `2`, ... again: a lower `$sequence` than
every seeded row (offset-ordered bulk deletes such as
`record_filter_tables_delete_offset` then picked other rows than the candidate)
or a duplicate key against a seeded row. After the records are loaded the
loader moves the sequence of every table it wrote with a fixture sequence to
`MAX(_id) + 1` through the reference's raw-statement API (`Database::query()`,
`setval(pg_get_serial_sequence(...))`) and prints one `sequence ...: next N`
line per table. MariaDB/MySQL advance `AUTO_INCREMENT` on their own and
DocumentsDB on MongoDB assigns its own ids, so only PostgreSQL tables are
changed.

Importers outside that set are refused before any document is written. In
particular, messaging rows, video rows, compute resources and site logs still
need reference adapters. Two user

particular, storage objects, messaging rows, function executions, site logs,
site assets and Worker bundles still need reference adapters. Two user
particular, storage objects, messaging rows, compute resources and site logs
still need reference adapters. Two user
fixtures carry historical provider credentials that require old instance keys
not configured here: `identities-users.jsonl` (version 7) and
`session-provider-users.jsonl`; keep them out of a plan until those keys are
provided. `identities-campaign-users.jsonl` is `identities-users.jsonl` with its
one version-7 refresh credential replaced by the plaintext the manifest expects
(`synthetic-historic-refresh-credential`); use it in a campaign plan. `session-provider-campaign-users.jsonl` is
`session-provider-users.jsonl` with project B's sealed refresh credential replaced by
the plaintext the manifest expects (`synthetic-session-provider-refresh-b`); project A
already stores plaintext credentials.

The command is invoked once, from the repository root, with:

| Variable | Value |
|---|---|
| `PARITY_SIDE` | `reference` |
| `PARITY_REFERENCE_URL` | `http://127.0.0.1:<port>` |
| `PARITY_REFERENCE_DIR` | Absolute reference checkout |
| `PARITY_REFERENCE_COMMIT` | Frozen commit |
| `PARITY_COMPOSE_PROJECT` | Isolated compose project |
| `PARITY_SEED_PLAN` | Absolute path to the resolved plan |
| `PARITY_FIXTURES_DIR` | Absolute fixtures directory |
| `PARITY_OPENSSL_KEY_V1` | The shared parity key (never log it) |
| `PARITY_REFERENCE_EMAIL`, `PARITY_REFERENCE_PASSWORD` | Optional console credentials |

It exits `0` only after every plan entry is loaded; stdout and stderr are
captured in `seed/reference.log`. A non-zero exit blocks the campaign before any
comparison.

### Development error diagnostics

The reference runs with `_APP_ENV=development` by default because the mock
OAuth providers and the mock password-breach validator are development-only.
Development error bodies append `file`, `line` and `trace` (host paths and
stack frames) that no other deployment reproduces. The runner passes
`--normalize-dev-errors` to `parity-http` in that mode; the comparator removes
only those three top-level fields from both error bodies before equality and
assertions. `message`, `code`, `type`, `version` and every success body are
still compared. `--reference-env production` disables the normalization and the
development-only routes.

## 7. Execution and report

Each manifest runs exactly once:

```sh
target/debug/fullboard-migration parity-http \
  http://127.0.0.1:8080 \
  http://127.0.0.1:8787 \
  crates/fullboard/migration/scenarios/<manifest>.json
```

The comparator writes one JSON object per scenario to stdout and exits `0` only
when every scenario passes. The runner records the exit status even when it is
non-zero; a manifest that writes no record is a fatal entry, not a pass.

The output directory contains:

```text
<out>/
  report.json                 machine-readable report
  report.md                   human-readable report
  seed-plan.txt               the plan given to both sides
  manifests.jsonl             one summary object per manifest
  manifests/<name>.jsonl      raw comparator records
  manifests/<name>.stderr.log comparator diagnostics
  reference.log               compose output and failure logs
  reference-health.log        health poll trace
  candidate.log               wrangler output
  candidate-health.log        health poll trace
  seed/candidate.log          importer and D1 output
  seed/candidate-commands.txt importer/fixture order
  seed/reference.log          reference importer output
  teardown.log                compose teardown output
```

`report.json` starts with `schema`, `generated_at`, `started_at`, `status`
(`passed`, `failed` or `blocked`), `executed`, and the reference, candidate,
seed and execution metadata. `manifests[]` holds `name`, `command`, `exit_status`,
`duration_ms`, `scenarios`, `states` (`passed`/`failed`/`blocked`),
`classifications`, `fatal`, `note` and `diffs[]`. `totals` sums the states and
classification occurrences. A passed report requires every manifest to have at
least one scenario and every scenario to be `passed`.

### Diff classification

`parity-http` reports assertions, not response payloads; the raw record carries
the scenario ID, contract ID, state, both statuses and the difference strings.
The report assigns a primary class to every non-passing scenario:

| Class | Comparator difference strings | Meaning |
|---|---|---|
| `status` | `expected HTTP N`, `concurrent request expected HTTP N` | Status mismatch against the manifest expectation |
| `header` | `header X`, `required header X missing`, `response header X did not match its expected value`, `response Location parameter X did not match its expected value` | Named, required, exact or Location-query header mismatch |
| `body` | `JSON body`, `response body`, `invalid JSON body`, `response body differs from the expected SHA-256`, `concurrent response body`, `normalization path ...`, `response JSON pattern ...`, `response JSON assertion at ...` | Byte, JSON, SHA-256, normalization or JSON assertion mismatch |
| `timing` | `duration from ... differs from Ns` | RFC 3339 duration assertion outside tolerance |
| `capture` | `capture X missing or empty`, `header capture X missing or empty`, `response JSON assertion against capture at ...` | A value needed by a later scenario was unavailable |
| `blocked` | scenario `state` is `blocked` | Request or capture could not be built |
| `other` | anything else | Unclassified difference; inspect the raw record |

When a scenario produces several differences, the primary class follows
`status` > `header` > `timing` > `body` > `capture` > `other`; `blocked`
overrides all. `classifications` counts occurrences, not scenarios, because one
scenario can fail more than one dimension. The raw difference list is kept in
`diffs[].differences` for every failing scenario.

Typical divergence is diagnosed in this order: `status` first (the route or its
authorization differs), then `header` (cookies, `Allow`, `Location`, caching or
content type), then `body` (field shapes, defaults, ordering), then `timing`
(only where the manifest asserts a duration), then `capture` (the scenario
sequence itself diverged earlier).

### Exit status

| Code | Meaning |
|---|---|
| `0` | Campaign passed, `--check` clean, `--dry-run` or `--list` completed |
| `1` | A boot, seed or report step failed, a scenario failed, or a manifest was fatal/incomplete |
| `2` | Usage error, missing prerequisite (`--check`), or a pre-run configuration blocker |

A `blocked` report is written whenever a run stops after the output directory
exists: preflight failure, compose failure, unhealthy boot, seed failure or an
interrupt. It records the stage and reason, and teardown still runs.

### Partitioned runs

The manifests were written against a freshly seeded state, and many of them
write shared fixtures without cleaning up: the relationship suites all create
and link rows in `parity-relationship/relation-tables`,
`database-transaction-dependent-numeric.json` and `record-numeric-changes.json`
both change record `meter`, and a dozen suites write `bulk-items` in
`parity-bulk-red`. In one shared state, a later manifest observes an earlier
manifest's writes on **both** sides: the two systems agree, and the manifest's
own expectation fails (`409`/`409` on a create, `404`/`404` on a deleted row,
extra related keys). Those failures hide the comparison the manifest was written
for. `--partitions` gives every group of compatible manifests its own fresh
state, as the RFC requires.

**Conflict analysis.** `crates/fullboard/migration/ab-partitions.mjs` derives,
for every registered HTTP manifest, the resources it reads and writes from its
methods, paths, project headers and bodies, and writes the groups to
`crates/fullboard/migration/ab-partitions.json`. Two manifests conflict when one
writes a resource the other reads or writes; the groups are a colouring of that
conflict graph. The model is conservative (header comment of the script):

| Request | Resource |
|---|---|
| `/v1/{databases,tablesdb,documentsdb,vectorsdb}/<db>/{tables,collections}/<t>/...` | `[project, db, <db>, <t>]`; a whole table, because sequences, offsets, unique indexes and bulk filters make any row write visible table-wide |
| the same, in a database with a relationship (manifest or `*-collections.jsonl`) | `[project, db, <db>]`, because relationship writes cascade across its tables |
| transaction routes | `[project, tx, <id>]`; staged operations also write the table in their body |
| `/v1/account`, `/v1/users`, `/v1/teams`, any session, cookie or JWT | `[project, auth]` |
| `/v1/projects/<id>/...`, `/v1/organization/projects/<id>/...`, `/v1/project/...` writes | the whole project and its console catalog entry |
| a Host header naming a seeded or created proxy rule domain | a write of the rule's whole project (executions, logs) |
| any other request in a project | a read or a write of the whole project |
| `/v1/mock/...`, `/v1/health...`, console pages | global `mock`, `health`, `console-ui` |

Captured path values (`{{name}}`) are unique to the manifest and never overlap.
At the time of writing the analysis finds 359 conflicting pairs among the 124
manifests and 15 groups; the largest conflict clique (the compute and proxy
suites on `parity-proxy-a`) also has 15 members, so 15 is the minimum for this
model. Regenerate and check:

```sh
node crates/fullboard/migration/ab-partitions.mjs            # rewrite ab-partitions.json
node crates/fullboard/migration/ab-partitions.mjs --check    # exit 1 when the checked-in file is stale
node crates/fullboard/migration/ab-partitions.mjs --verify FILE
node crates/fullboard/migration/ab-partitions.mjs --explain database-many-to-many.json database-many-to-one.json
```

`--check` and the run refuse a partition file that places a selected manifest
in no group or in two, names an unregistered manifest, or puts two conflicting
manifests in one group (`--verify`). A file generated from other manifests or
fixtures is a warning. A hand-written file is accepted when it passes
`--verify`, which is how a smaller, finer split can be tried.

**Execution.** With `--partitions FILE` the runner:

1. migrates and seeds the candidate D1 state once (`<out>/candidate-state`);
2. for the first group, boots and seeds the reference as in an unpartitioned
   run;
3. for every group, gives the reference a fresh state (below), copies the
   seeded candidate state to `<out>/partitions/<id>/candidate-state`, starts
   `wrangler dev` on it, runs the group's manifests in file order and stops the
   Worker;
4. merges every manifest into one `manifests.jsonl`, `report.json` and
   `report.md`.

`--only` selects manifests inside the groups and drops groups left empty.
`--fail-fast` stops at the first failing manifest and records every manifest of
the remaining groups as not run. A boot, reset or seed failure in any group
writes a blocked report that still carries the manifests already compared.

Reference reset modes:

| Mode | Per later group | Proof of freshness |
|---|---|---|
| `reseed` (default) | `docker compose down -v --remove-orphans`, `up -d`, health, the reference seed command with the same plan | the stack and every volume are recreated |
| `snapshot` | stop (10 s grace; the volumes are overwritten), remove containers and their anonymous volumes, restore every compose volume from a snapshot taken right after the first seed (after a 60 s clean stop), health | each restored volume is fingerprinted (paths, types, modes, owners, symlink targets, SHA-256 of every file) and must equal the snapshot's fingerprint, otherwise the run stops blocked |

The snapshot covers every volume `docker compose config` declares, including
the pinned `appwrite-builds`; a declared volume that did not exist at snapshot
time is removed before each later group. Snapshot volumes are labelled
`fullboard.ab-parity.snapshot=<compose project>` and removed at teardown.
Function runtime containers that `openruntimes-executor` starts outside Compose
are not part of either reset, exactly as they are not part of the unpartitioned
teardown.

The candidate's `[build]` step runs at most once: the first boot of a
partitioned run builds as usual (unless `--skip-candidate-build`), and every
later boot serves the same bundle through `<out>/wrangler.prebuilt.toml` (the
`wrangler.toml` without `[build]`, absolute paths, `.dev.vars` passed with
`--env-file`).

The report keeps the `fullboard.ab-parity/1` schema and its totals semantics.
Each manifest entry gains `partition`, and `report.json` gains `partitions`
(`file`, `sha256`, `reference_reset`, `groups[]` with each group's manifests and
reference, candidate and comparison durations). `partitions.json` is the copy of
the partition file used; `partitions/<id>/` holds that group's reference,
candidate, health and seed logs; in `snapshot` mode `reference-snapshot.txt` and
`partitions/<id>/reference-restore.log` hold the fingerprints.

**Measured isolation, 2026-11-26.** Reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`, candidate bundle SHA-256
`950ea7ee…cc76` (served with `--skip-candidate-build`), the 105-entry plan of
§11 with the sequence-advancing seeder, and five manifests that share
fixtures: `database-many-to-many`, `database-many-to-one`,
`database-transaction-dependent-numeric`, `record-numeric-changes` and
`record-filter-mutations` (groups `p01`, `p02`, `p02`, `p03`, `p11`).

| Run | Passed | Failed | `database-many-to-one` | `record-numeric-changes` |
|---|---:|---:|---:|---:|
| one shared state (no `--partitions`) | 54 | 91 | 0 / 9 | 25 / 70 |
| `--partitions`, `--reference-reset snapshot` | 71 | 74 | 3 / 9 | 39 / 70 |
| `--partitions`, `--reference-reset reseed` | 71 | 74 | 3 / 9 | 39 / 70 |

In the shared state `database-many-to-one` read the links that
`database-many-to-many` left in `relation-tables` (three scenarios fail at
`/parents`), and `record-numeric-changes` started from the counters
`database-transaction-dependent-numeric` had already moved: 14 scenarios
changed, three of them into a reference/candidate status split (`200`/`400`)
that no fresh state produces. Partitioned, every scenario of the five
manifests has the same state, statuses and difference list in `snapshot` and
`reseed` mode, every restore matched all 16 volume fingerprints, and teardown
left no project or snapshot volume. The remaining failures are reference
versus candidate differences on a fresh state (for example
`many_to_many_create` 202/202 with a different `/default`). Evidence:
`/tmp/opencode/part-snapshot`, `/tmp/opencode/part-single`,
`/tmp/opencode/part-reseed`, outside the repository.

Cost per group: candidate copy and boot 2–4 s. Reference reset in `snapshot`
mode 57 s (stop with 10 s grace 13 s, copy back 18 s, fingerprint check 13 s,
boot and health 13 s; re-measured on `database-many-to-many` +
`database-many-to-one`, `/tmp/opencode/part-snapshot2`, same results as
above) against about 230 s in `reseed` mode, of which about 190 s is the
reference seed command. The first group also pays the reference boot and seed
(about 2 min) and, in `snapshot` mode, the clean stop and the copy of about
1.9 GB of volumes (mostly PostgreSQL); the candidate is migrated and seeded
once (about 2.5 min). For the full 15-group run the estimate is about 35–40 min
in `snapshot` mode and about 75 min in `reseed` mode, each including the
roughly 15 min of comparisons that the single-state run of §11 took (about
22 min end to end).

## 8. Teardown

Unless `--keep-reference` or `--keep-candidate` is passed:

- `wrangler dev` receives `SIGTERM`, then `SIGKILL` after 15 seconds if it has
  not exited; its local state stays under the output directory.
- Docker runs `docker compose --project-name fullboard-parity -f ... down -v
  --remove-orphans`, including volumes. Nothing from the campaign remains
  running.
- Teardown is registered for normal exit, failures and `INT`/`TERM`/`HUP`.

Compare-only starts nothing and stops nothing.

## 9. Current environment

At the time of writing, `--check` exits `2` with these blockers on this machine:

```text
missing  docker is not installed (install Docker Engine with the Compose plugin)
missing  docker compose (or docker-compose) is not available
missing  php is not installed (the RFC reference stack requires PHP 8.5+)
missing  composer is not installed (the RFC reference stack requires Composer)
missing  Appwrite reference checkout not found: <repo>/../appwrite-reference
missing  cannot build the compose command (check --compose-file and --compose-profile)
missing  reference port 8080 is already in use (choose --reference-port)
missing  FULLBOARD_PARITY_OPENSSL_KEY is not set (base64; shared by both sides)
missing  candidate .dev.vars not found: crates/fullboard/worker/.dev.vars
missing  reference seed command not set (--reference-seed-command ...)
```

Also present: Bash 5.2, Node 24, Git, `jq`, `curl`, Wrangler 4.166.0 matching
the pin, the migration binary, 124 valid HTTP manifests (3,017 scenarios) and a
default seed plan whose 66 project fixtures are all accepted by their importer.
Port `8080` is held by an unrelated local Java process; `--reference-port` moves
the campaign off it. `crates/fullboard/worker/.dev.vars` is git-ignored and must
be created from `.dev.vars.example`.

The `.env` in the current repository is not the frozen checkout: a managed run
must point `--reference-dir` at a checkout whose HEAD is exactly
`f5ceb0b92ad128b13f81110b85f63d044d426654`. `--check` reports the mismatch and
refuses the run.

## 10. What a pass would and would not prove

A passed report proves that, on this machine, with one shared seed plan and
these environment variables, the reference and the candidate agreed on every
scenario in the 124 registered HTTP manifests: status, selected headers, JSON
or bytes after documented normalization, and the timing assertions. It also
proves that the candidate ran the same fixtures as the reference according to
the plan.

It does **not** prove:

- remote SaaS provider delivery, Cloudflare network behaviour, TLS, DNS, or
  global propagation;
- parity for the WebSocket comparator (`parity-realtime`) or for scenario
  manifests outside the HTTP registry, including the candidate-only
  `database-spatial.json` and `storage-compression.json`;
- parity for suites whose users, teams, databases or records are absent from the
  seed plan;
- behaviour under load, multi-tenant migration, or rollback;
- that the reference-side importer loaded every field, beyond its own exit
  status.

A skipped scenario, a substituted local collaborator, a manifest without a
record, or a failed manifest forbids a full parity claim. Record the report,
`seed-plan.txt` and the candidate and reference commits with the release
evidence.
## 8. First execution — 2026-11-26 (empty state)

The runner was executed for the first time on this machine. Docker 29.1.3, Compose 2.40.3,
PHP 8.5.13 and Composer 2.7.1 were installed; the reference image was built from the frozen
checkout (`appwrite-parity:f5ceb0b9`) and the `separate` stack booted with PostgreSQL, Redis,
Traefik and the task/worker containers.

Two runner defects surfaced and are fixed:

- the managed flow never set `CANDIDATE_URL` (only `--candidate-url` did), so the candidate
  health poll requested `"/v1/health/version"` with no host and timed out;
- both sides gate `/v1/health/db` with `health.read`, so a guest call answers **401** once the
  project row and the auth gate are served; the readiness poll now accepts 401 alongside 200.

Result of the one-manifest run (`account-lifecycle.json`, `--skip-seed`, 30 scenarios):

**0 passed, 28 failed, 2 blocked.** The failures are not reference-vs-candidate differences:
the reference and the candidate returned the **same 404** on every failed request (the
manifest expects seeded users/sessions). The two sides agree with each other; the manifest
expectations need the seed plan.

The remaining adapter is the reference-side seeder: the shared plan creates projects and keys
whose secrets are stored through Appwrite's `encrypt` filter, so SQL insertion alone cannot
reproduce them. The seeder must run inside the reference container and create the
`projects`/`keys` documents through the platform database factory. Until it exists, a seeded
A/B campaign cannot run; `--skip-seed` is a reachability and empty-state smoke only.

## 9. Seeded execution — 2026-11-26 (project/team/user plan)

The shipped reference adapter loads projects, teams and users. The campaign was run with a
merged project fixture (`fixtures/campaign-projects.json`, 111 projects) plus every
`*-teams.jsonl` and `*-users.jsonl` whose project is in that set, excluding the two user
fixtures that need historical instance keys. The plan has 45 entries:

```sh
set -a; . /tmp/opencode/parity.env; set +a
sg docker -c "env _APP_IMAGE=appwrite-parity _APP_VERSION=f5ceb0b9 \
  crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/opencode/ab-final2 \
  --reference-dir /tmp/opencode/appwrite-reference \
  --reference-port 18080 --candidate-port 18787 \
  --seed-plan /tmp/opencode/broad2.plan"
```

Reference: `f5ceb0b92ad128b13f81110b85f63d044d426654`; candidate bundle built from the
current tree; Docker 29.1.3, Compose 2.40.3, PHP 8.5.13, Wrangler 4.166.0. The reference ran
with `_APP_ENV=development` and the comparator normalized only `file`/`line`/`trace` in
error bodies.

**Result: 722 passed, 1,478 failed, 317 blocked across 124 manifests (2,517 recorded
scenarios; five manifests produced no record and are counted as fatal).** This is a
candidate-versus-reference result, not a parity claim for the failed scenarios.

Five manifests passed completely:

| Manifest | Scenarios |
|---|---:|
| `http-origins.json` | 37/37 |
| `oauth2-callback.json` | 2/2 |
| `oauth2-mock.json` | 9/9 |
| `oauth2-start.json` | 2/2 |
| `users-impersonation.json` | 11/11 (after the user defaults fix) |

The same run found and fixed these candidate divergences from the reference:

- CORS listed `X-Request-Id` in both the allowed and exposed headers. The reference lists
  neither; the correlation header is still echoed on the wire. Candidate proofs were
  updated to the reference-verbatim lists.
- Imported users without an explicit `impersonator` lost the reference's `false` default,
  and imported users omitted the reference's null `emailCanonical`, `emailIsFree`,
  `emailIsDisposable`, `emailIsCorporate`, `emailIsCanonical` and `passwordPwned` keys.
  The importer now emits the reference document shape.
- Scope refusals for API keys and sessions used a generic `User (role: …)` prefix. The
  reference names the credential identity (`app.<project>@service.<host>` for keys, the
  account email for sessions) and the role. The console and directory fallbacks that
  deliberately catch a scope denial now match both denial shapes, so a console project key
  holding `projects.read` still reaches the server-side console path.
- The reference seeder must preserve fixture dates (`setPreserveDates(true)`), create
  project namespaces and collections, set reference user permissions, and load the team
  before its memberships; the first version silently left sessions unreadable because
  the user document had no `read("any")` permission.

The remaining failures are dominated by seed gaps rather than observed reference
behaviour: the D1 fixture plan imports databases, collections, records, storage objects,
messaging rows, compute resources, variables, devices and site logs, while the reference
adapter loads only projects, teams and users. The largest failing suites are the transaction
and record families (for example `database-transaction-bulk-upserts.json` 5 passed / 56
failed, `record-numeric-changes.json` 5 / 56, `database-transaction-upserts.json` 5 / 50).
Both sides return the same 404 or a schema-not-found response for the unseeded resources.
Storage uploads, typed databases, compute variables and site logs show the same pattern.

Other measured gaps that are not seed gaps:

- Seven manifest families name projects that no fixture defines: `users.json`
  (`parity-users-a/b`), `teams.json` (`parity-teams-a/b`), `session-jwt.json`
  (`parity-jwt-a/b`), `presences.json`, `project-oauth2.json`, `storage-upload-policy.json`
  and `storage-compression.json`. The RFC names the first three as empty starting projects but
  the repository has no project fixtures for them.
- The candidate deliberately refuses a standard key on a project with a service or protocol
  disabled; the reference lets a key through. `project-controls.json` exercises that
  difference (`controls_trusted_service_bypass`, `controls_trusted_rest_bypass`). This is a
  policy decision, not a data gap, and needs a product ruling before changing either side.
- Five manifests are fatal in the comparator rather than parity failures:
  `function-recurring.json` and `native-build-results.json` time out at the 30 s request
  budget; `oauth2-login.json` and `oauth2-return.json` use a Set-Cookie capture shape the
  comparator rejects; `passkeys.json` carries a WebAuthn user handle the comparator rejects.
- Project directory listings differ on `consoleAccessedAt`: the reference updates the
  project's access timestamp while serving the directory, the candidate returns the imported
  fixture value. The manifests do not normalize that field in the directory scenarios.

No remote deployment was attempted. The evidence directory `/tmp/opencode/ab-final2` contains `report.json`,
`report.md`, the plan, seed logs and one JSONL record per manifest; it stays outside the
repository.

## 11. Integrated execution — 2026-11-26 (database plan)

Snapshot: candidate revision `b498437877` (seeder and comparator) with the Worker bundle
of `da25416438` (SHA-256 `950ea7ee…cc76`, unchanged since the verified freeze), reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`, `_APP_DOCUMENTSDB=enabled`,
`_APP_VECTORSDB=enabled`, `_APP_ENV=development`.

The reference adapter now also loads `databases-sql`, `collections-sql` and `records-sql`
(see "Reference importer"). The plan has 105 entries in dependency order: 1 `projects-sql`
(`campaign-projects.json`, 119 projects), 14 `teams-sql`, 34 `users-sql`, 18
`databases-sql`, 23 `collections-sql`, 15 `records-sql`.
`database-transaction-bulk-upserts-records.jsonl` is left out: it contradicts
`database-transaction-upserts-records.jsonl` on `bulk-tables/bulk-items` (same row with a
different `tag` under a unique index), so the two cannot be loaded together.

```sh
set -a; . /tmp/opencode/parity.env; set +a
sg docker -c "env _APP_IMAGE=appwrite-parity _APP_VERSION=f5ceb0b9 \
  crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/opencode/ab-integrated-2 \
  --reference-dir /tmp/opencode/appwrite-reference \
  --reference-port 18080 --candidate-port 18787 \
  --seed-plan /tmp/opencode/final.plan"
```

**Result: 1,489 passed, 1,378 failed, 150 blocked across 124 manifests (3,017 scenarios;
no fatal manifest).** §9 recorded 722 / 1,478 / 317 over 2,517 scenarios; the totals
differ because the five previously fatal manifests now run to completion. This is a
candidate-versus-reference result, not a parity claim.

Six manifests pass completely: `http-origins.json` (37), `users-impersonation.json` (11),
`oauth2-mock.json` (9), `oauth2-return.json` (5), `oauth2-callback.json` (2) and
`oauth2-start.json` (2).

How the remaining failures break down (re-derive from `report.json`):

- **Unseeded state on both sides.** 428 failures return the same 404 from both endpoints.
  They concentrate in families the reference adapter cannot load yet: OAuth2 provider apps
  (`oauth2-provider-start.json` 49/49, `project-oauth2.json` 38/38,
  `oauth2-pkce-start.json` 13/13), Storage (`storage-acl.json` 29/30), compute, variables,
  sites, deployments and proxy rules.
- **Client address.** Server-side session creation answers 201 on both sides but differs
  at `/ip`, `/countryCode`, `/countryName`: the reference resolves the client behind Docker
  and Traefik, the candidate reads `cf-connecting-ip`. Captures from those scenarios are
  then missing, which blocks most of `teams.json`, `session-jwt.json` and
  `account-devices.json`. This is an environment difference to equalise in the runner, not
  a behaviour to normalise away.
- **Candidate body differences** in seeded families, for example user credential fields
  (`/hash`, `/hashOptions`, `/targets/*/providerId`), presence `/metadata/device`, upsert
  `/count`, collection `bytesMax`/`bytesUsed` and VectorsDB collection attributes.
- **Relationship families** (`database-relationship-cascades.json` 81/115 failing,
  `-deletes`, `-select`, `-oneway`, transaction relationships) are still largely failing;
  one-way many-to-many relations cannot be written through the reference hook.
- **Policy.** `project-controls.json` 22/47 still differs on standard keys with a disabled
  service or protocol (§9); it needs a product ruling.

`passkeys.json` in this run used the comparator binary from before `5ab61d90b1`, whose
synthetic ES256 COSE key was malformed (missing `-2` label, `-2` in place of `-3`). Its 27
blocked scenarios must be re-read from a later run.

Evidence: `/tmp/opencode/ab-integrated-2` (`report.json`, `report.md`, `seed-plan.txt`,
seed logs, one JSONL per manifest), outside the repository.

## 12. Storage-seeded targeted runs — 2026-11-26

The plan `/tmp/opencode/plan-storage.plan` is the §11 plan (105 entries) plus ten
`storage-sql` entries, in dependency order: `storage-acl-buckets`,
`storage-policy-buckets`, `storage-compression-buckets`, `tokens-buckets`,
`videos-buckets`, `graphql-storage`, `realtime-parity-storage`, `teams-storage`,
`tokens-files`, `tokens-seed`. Both sides loaded every entry; the reference log warns
that `tokens-files.jsonl` stores `key: "token-file"`, which the reference derives as
`us.png` (§6). The candidate bundle was the one built for §11, so only the seed changed.

| Manifest | §11 passed / failed / blocked | Storage seed |
|---|---|---|
| `storage-acl.json` (30) | 1 / 28 / 1 | 18 / 11 / 1 |
| `storage-file-tokens.json` (10) | 4 / 6 / 0 | 9 / 1 / 0 |
| `storage-upload-policy.json` (9) | 0 / 9 / 0 | 0 / 9 / 0, now 201 on both sides instead of 404 |
| `videos.json` (11) | 3 / 8 / 0 | 6 / 5 / 0 |
| `graphql.json` (22) | 16 / 6 / 0 | 18 / 4 / 0 |
| `teams.json` (22) | 5 / 5 / 12 | 8 / 14 / 0 (with the client-address runner fix) |

No scenario that passed in §11 failed with the storage seed. What remains:

- **Candidate.** 401 messages differ (`storage-acl.json` denials,
  `tokens_expire_in_past_refused`, `videos_read_only_key_refused`); a created file token
  differs at `/expire`; in `teams.json` the candidate answers 401 to every request
  carrying a session captured from `POST /v1/users/{id}/sessions`, so
  `teams-role-opens-storage` is 200 on the reference (the seeded team file) and 404 on
  the candidate.
- **Manifest.** `storage-upload-policy.json` does not normalise `/$createdAt` and
  `/$updatedAt` of files created during the run, so no scenario in it can match; both
  sides refuse `storage_acl_file_update_owner_allowed` and `_delete_owner_allowed` with
  401 where the manifest expects success.
- **Not yet compared.** Upload-policy stripping (`/signature`, `/sizeOriginal`,
  `/sizeActual` for JPEG, WebP and SVG) and the reference accepting `svg_doctype` and
  `invalid_png` (201 where the manifest expects 400) need the response bodies.
- **Reference adapter.** `videos.json` needs `videos-sql` rows, which the adapter does
  not load.

Evidence: `/tmp/opencode/storage-2` (six manifests) and `/tmp/opencode/storage-3`
(storage-acl, storage-upload-policy, teams, storage-file-tokens, with the runner at
`9e5b3001db`), outside the repository. Both runs served the prebuilt bundle with the
worktree's `[build]` command removed for the run only: `wrangler dev` otherwise
rebuilds the Worker in the checkout it is started from.

## 13. OAuth2 and identities seed fixes — 2026-11-26

Targeted runs against `/tmp/opencode/ab-integrated-2` (the full seeded run with
`/tmp/opencode/final.plan`). The plan `/tmp/opencode/plan-oauth.plan` is
`final.plan` plus `users-sql:identities-campaign-users.jsonl`, with
`campaign-projects.json` regenerated as described in §6. Evidence:
`/tmp/opencode/oauth-3` (23 manifests; reference and candidate booted, seeded,
compared and torn down by the runner), plus `/tmp/opencode/oauth-4`
(`project-oauth2`, `http-origins`, `email-tokens` after the key metadata fix:
36/2/0, 37/0/0, 21/3/0).

| Manifest | Before p/f/b | After p/f/b | Root cause of the 404s |
|---|---|---|---|
| `oauth2-provider-start.json` | 0/49/0 | 48/1/0 | `parity-oauth-wire`/`-custom` live in `oauth2-provider-project.jsonl`, which the merge never read |
| `oauth2-pkce-start.json` | 0/13/0 | 13/0/0 | same project; once seeded, the candidate alone rate-limited the repeated start route |
| `oauth2-fixed.json` | 0/2/0 | 2/0/0 | `parity-oauth-fixed` lives in `oauth2-fixed-project.jsonl` |
| `project-oauth2.json` | 0/38/0 | 36/2/0 | `parity-oauth2-a/b` excluded (historical envelope) |
| `oidc-mock.json` | 0/4/0 | 4/0/0 | candidate had no `_APP_MOCK_OIDC_PRIVATE_JWK` |
| `native-oidc.json` | 0/11/19 | 8/15/7 | same; the remainder is a candidate body-reading defect |
| `identities.json` | 8/25/0 | 24/9/0 | users not seeded (version-7 envelope), then identities without owner permissions |
| `email-tokens.json` | 4/17/3 | 21/3/0 | reference tokens/sessions without owner permissions; candidate platform without type |
| `oauth2-login.json` | 6/2/5 | 6/2/5 | manifest pattern (see below) |

Neighbouring suites that use the same seeders and typed platforms did not
regress and several improved: `account-session-invalidation` 12/12/1 → 19/5/1,
`email-login` 18/3/3 → 23/1/0, `teams` 5/5/12 → 7/3/12, `account-mfa` 18/4/0 →
19/3/0, `account-contact` 23/9/0 → 24/8/0; `http-origins`,
`users-impersonation`, `oauth2-start`, `oauth2-mock`, `oauth2-callback`,
`oauth2-return`, `account-tokens`, `account-lifecycle` and `session-jwt` are
unchanged.

Remaining failures that the seed cannot fix:

- Manifest expectations that the frozen reference does not meet:
  `oauth2_provider_start_wordpress` (the reference config names
  `Appwrite\Auth\OAuth2\Wordpress` while the class file is `WordPress.php`, so
  PSR-4 autoload fails and the reference answers `project_provider_unsupported`);
  `project_oauth2_legacy_denies_other_organization` (reference `401
  user_unauthorized` from `app/controllers/shared/api.php` for a console user
  outside the project's organization); `oauth2_login_*_returns` (the reference
  appends an empty fragment, `…state=local-session#`, via `URL::unparse`, which
  `[?&]state=…(?:&|$)` rejects); `identity_owner_cursor_is_scoped` (both sides
  `400 general_cursor_not_found`); `identity_shared_address_still_reserved` (the
  reference's guest `findOne('identities')` cannot read owner-permissioned
  identities and creates the account); the two identity GraphQL mutations (both
  sides `204`).
- Candidate defects, listed for a Worker follow-up: native id-token sign-in
  reads a consumed body; impersonated `GET /v1/account/identities` returns an
  empty list; `GET /v1/users/identities` masks provider tokens for an API key;
  the invalid-query message omits the reason; OAuth2 success redirects omit the
  reference's trailing `#`; `wordpress` starts instead of answering
  `project_provider_unsupported`; the legacy `PATCH /v1/projects/{id}/oauth2`
  projection (`project_oauth2_legacy_updates_masked_projection`) differs on the
  embedded keys' `secret`, `accessedAt` and `$updatedAt` once the fixture keys
  carry deterministic `$id`/`name`/dates (`/tmp/opencode/oauth-4`).
- Environment noise not normalized by the manifests: session `ip`/country
  (Docker gateway vs loopback) and `accessedAt`.


## 14. Compute and proxy seeding — 2026-11-26

`compute-sql` and `rules-sql` reference adapters (§6) run against the 105-line seeded plan
plus nine lines, in this order after the existing entries:

```text
compute-sql:deployment-mutations-compute.jsonl
compute-sql:project-variable-resources.jsonl
compute-sql:proxy-compute.jsonl
compute-sql:site-static-compute.jsonl
compute-sql:function-event-resources.jsonl
rules-sql:compute-activation-rules.jsonl
rules-sql:proxy-rules.jsonl
rules-sql:site-static-rules.jsonl
rules-sql:worker-runtime-rules.jsonl
```

Targeted run (`--only` these eleven manifests in registration order, all 114 plan lines
seeded on both sides). Before is the 105-line full campaign, where these resources were not
seeded on either side; most scenarios answered 404 on both.

| Manifest | Before passed / total | After passed / failed / blocked |
|---|---:|---:|
| `proxy-rules.json` | 5 / 29 | 12 / 8 / 9 |
| `proxy-compute-mutations.json` | 2 / 25 | 2 / 8 / 15 |
| `site-static.json` | 0 / 17 | 0 / 16 / 1 |
| `worker-runtime.json` | 0 / 6 | 0 / 6 / 0 |
| `compute-variables.json` | 1 / 19 | 5 / 14 / 0 |
| `project-variables.json` | 4 / 21 | 8 / 13 / 0 |
| `function-events.json` | 1 / 9 | 4 / 5 / 0 |
| `compute-catalog.json` | 1 / 13 | 10 / 3 / 0 |
| `compute-activation.json` | 1 / 14 | 13 / 1 / 0 |
| `deployment-mutations.json` | 5 / 18 | 14 / 4 / 0 |
| `deployment-downloads.json` | 2 / 8 | 3 / 5 / 0 |

Remaining failures, by cause (bodies were captured from both kept sides before teardown):

- Reference-seeder limit (no build, no artifact, no Worker bundle or site assets on either
  side): site domain serving (`site-static`, reference 500, candidate 503), function and SSR
  domains (`worker-runtime`, `/variables` hosts in `project-variables`), execution results in
  `compute-variables` and `function-events`. The candidate side also needs the
  `site-assets`/`worker-bundle` object steps, which `run-ab-parity.sh` does not run because
  they are not `*-sql` importers.
- Fixture problem: `parity-proxy-a/b` have no `teamId`, and the reference's variable create
  builds `Role::team('')` and answers 500 (`Role "team" must have an ID value`); the
  following variable scenarios cascade to 404 on the reference. Function and site fixtures
  without `$createdAt`/`$updatedAt` get the reference's current time, the candidate `""`.
  `deployment-mutations-compute.jsonl` has more ready deployments than
  `compute-catalog.json` counts (`/total`). `proxy-compute.jsonl` gives two deployments
  sequence `921`.
- Candidate differences: a secret variable's `value` is `null` on the candidate and `""` on
  the reference (the manifests assert `null`); a function without `interval` reads `null` on
  the candidate and `0` (the `Func` model default) on the reference; the reference fulltext
  rule search `imported-deployment-a` matches all four `imported-*` rules, the candidate one;
  a newly created API rule's origin is refused (403) by the candidate; redirect rules created
  through the API do not route on the candidate (404 vs 302); `deploymentCreatedAt` and the
  manual rule's `$updatedAt` differ after deleting the active deployment.
- Manifest or environment: `deployment-downloads` reads archives that only
  `deployment-uploads.json` creates; proxy create/verify `logs` and `records` come from live
  DNS checks; `proxy_create_disallows_reserved_site_prefix` (201/201) and
  `proxy_foreign_cursor_hidden` (400/400) agree on both sides but not with the expectation;
  `deployment-mutations` runs after `compute-activation` has moved the active deployments.

Evidence: `/tmp/opencode/compute-6` (full plan) and `/tmp/opencode/compute-5` (reduced plan,
same counts); bodies in `/tmp/opencode/compute-4-probe` and `/tmp/opencode/compute-6-probe`.

## 15. Seed-state fixes — 2026-11-26 (targeted database manifests)

Snapshot: seeder and importers at `88737084ff`, the same Worker bundle for both
columns below (`index_bg.wasm` SHA-256 `8b4e1ee6…`), reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`. Ten manifests:
`record-numeric-changes`, `database-transaction-dependent-numeric`,
`-bulk-creates`, `-bulk-upserts`, `-upserts`, `record-attribute-operators`,
`database-transaction-queries`, `-mutations`, `-operations`,
`database-transactions`.

| Run | Importers / plan | Passed / 624 |
|---|---|---|
| `/tmp/opencode/seedfix-0` (control) | old importers, `final.plan` (§11) | 455 |
| `/tmp/opencode/seedfix-1` | merged imports, `plan-seedfix.plan` (§11 plan + `database-transaction-bulk-upserts-records.jsonl` + both `*-transactions.jsonl`) | 553 |

`/tmp/opencode/seedfix-2` loads `database-transaction-bulk-upserts-tables-records.jsonl`
instead of `database-transaction-upserts-records.jsonl` and runs
`database-transaction-bulk-upserts` alone: 79/81. `/tmp/opencode/seedfix-3` reruns
`database-transaction-bulk-creates` after the imported create log was completed from
the schema: 54/77, with `commit_preserves_historical_record` now passing.

Of the 71 remaining failures in `seedfix-1` (bulk-creates taken from `seedfix-3`),
42 return the same status from both sides and fail only the manifest's own
assertions (for example `*_stage_delete_of_created`: 404 on both, the manifest
expects 204). That is campaign state or manifest drift, not a candidate
difference. 28 are body differences and 1 is a status difference
(`txn_operations_documents_reject_other_project`, 400 against 404). Among the body
differences, the Worker stages a create or upsert with every attribute filled while
the reference's staged view shows the submitted data (`/count`, `/phase` on
`txn_upsert_*_stage_*` and `txn_bulk_create_legacy_read_historical_pending_record`).
This is a candidate-versus-reference result, not a parity claim.

## 16. Full partitioned execution — 2026-11-26

Snapshot: candidate revision `1f9d559c35`, Worker bundle built from it (SHA-256
`d43bd22f…`, newer than every source file), reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`. All fixes from §11–§15 are merged:
storage, compute/rules, OAuth2 and identities, transactions and devices seeding;
importer merge semantics; client-address equalisation; relationship shapes;
body-only write parameters; console admin writes; encoded server session
secrets.

```sh
set -a; . /tmp/opencode/parity.env; set +a
flock /tmp/opencode/ab-campaign.lock sg docker -c "env _APP_IMAGE=appwrite-parity _APP_VERSION=f5ceb0b9 \
  crates/fullboard/migration/run-ab-parity.sh --out /tmp/opencode/ab-final-partitioned \
  --reference-dir /tmp/opencode/appwrite-reference --reference-port 18080 --candidate-port 18787 \
  --seed-plan crates/fullboard/migration/ab-seed.plan \
  --partitions crates/fullboard/migration/ab-partitions.json --reference-reset snapshot \
  --skip-candidate-build --health-timeout 600"
```

The plan (`crates/fullboard/migration/ab-seed.plan`, 129 entries, SHA-256
`c9036493…`) is versioned with the partitions (15 groups). Wall time 52 min
(21:06–21:58 UTC), including the reference boot, seed and 14 snapshot restores
(every restore matched all 16 volume fingerprints).

**Result: 2,260 passed, 668 failed, 89 blocked across 124 manifests (3,017
scenarios, no fatal manifest).** §11 recorded 1,489 / 1,378 / 150 on the same
scenario count. 535 of the 668 failures return the same status on both sides
(body or manifest-expectation differences); 133 differ in status. This is a
candidate-versus-reference result, not a parity claim.

Fourteen manifests pass completely: `database-transaction-operators.json` (32), `database-transaction-queries.json` (72), `http-origins.json` (37), `oauth2-callback.json` (2), `oauth2-fixed.json` (2), `oauth2-mock.json` (9), `oauth2-pkce-start.json` (13), `oauth2-return.json` (5), `oauth2-start.json` (2), `oidc-mock.json` (4), `presences.json` (8), `record-numeric-changes.json` (70), `teams.json` (22), `users-impersonation.json` (11).

The largest remaining groups are relationship cascades and deletes, passkeys,
transaction bulk creates and nested updates, compute/proxy suites that need a
real build on the reference (a reference-seeder limit), messaging (no
reference messaging seeder yet) and `project-controls.json` (22, pending the
product decision of §9). Evidence: `/tmp/opencode/ab-final-partitioned`,
outside the repository.

## 17. Full partitioned execution after the third fix wave — 2026-11-27

Snapshot: candidate `5c3f06e4ab` (all wave-3 branches merged: relationships, transactions
and records, auth/accounts/passkeys, compute/proxy/sites, console/messaging/storage),
Worker bundle SHA-256 `a9e779c8…` built from it, same reference, plan
(`ab-seed.plan`, now 143 lines) and 15 partitions as §16. Unit tests 109/109.

**Result: 2,703 passed, 290 failed, 28 blocked across 124 manifests (3,021 scenarios, no
fatal manifest); 42 manifests pass completely.** §16 recorded 2,260 / 668 / 89. This is a
candidate-versus-reference result, not a parity claim.

The remaining failures concentrate in suites whose reference side needs real builds or
executions (sites, functions, deployments), in `project-controls.json` (pending product
decision), in documented candidate privacy and hardening choices (P-01, P-02, P-21, SVG/PNG,
SMTP private hosts) and in a long tail of single-digit manifests. Evidence:
`/tmp/opencode/ab-final-2`, outside the repository.
## 18. Servable seeded deployments — 2026-11-27

§14 classified every scenario that executes a function, serves a site or downloads an
archive as a reference-seeder limit. That is no longer true. The reference stack the
runner boots (`docker-compose.yml`, profile `separate`) carries the jobs-service
orchestrator (`ghcr.io/open-runtimes/orchestrator/orchestrator:5.0.0`), the executor
(`openruntimes/executor:1.3.7`) and the runtime images `openruntimes/node:v5-22`,
`v5-24` and `openruntimes/static:v5-1`, all present locally, and a build needs no
network when the program has no dependencies.

### Mechanism

`crates/fullboard/migration/ab-programs.json` lists, per manifest, what its seeded
deployments carry. `run-ab-parity.sh` (`install_programs`) applies the entries of a
partition's manifests to that partition's fresh state, before its candidate boots:

| Entry | Candidate | Reference (`install-reference.php`, inside `appwrite`) |
|---|---|---|
| `overlays: ["compute-sql:<fixture>"]` | importer on the partition's D1 state | `seed-reference.sh` with `PARITY_SEED_OVERLAY=1` |
| `program: "<dir>/<name>"` | `worker-bundle` + `worker-bundle-local` of `<name>.worker.json` | `<name>.reference.cjs` as `index.js`, built through `Deployments::createFromDirectory()` (the path every reference build shares): orchestrator job, runtime `build.sh`, jobs-worker callbacks to `ready` |
| `site: "<build dir>"` | `site-assets` + `site-assets-local` | real site build of the same directory |
| `archive: {type, file}` | `compute-archive` + `compute-archive-local` | file at `Deployments::sourcePath()` or `<builds device>/<deployment>/<name>`, the paths `Deployments/Download/Get.php` reads |
| `reference: "skip"` + `reason` | installed | not installed; the reason is logged |
| `after: "<manifest>"` | — | — (`ab-partitions.mjs` keeps both in one partition, prerequisite first) |
| `scheduled: true` | the runner fires `/__scheduled` once after boot and at every minute boundary, as Cloudflare's Cron Trigger would | the reference schedulers run on their own |

After the builds reach `ready`, every document a build touched (the deployment, its
sibling deployments, the resource and a function's schedule) is put back to its seeded
value except `buildPath`, until it stays unchanged for three checks (site screenshots
arrive late). The executor's warm runtimes of the installed deployments are then
stopped (`Executor::deleteRuntime()`), because a screenshot leaves a site runtime warm
with the build-time environment (`OPEN_RUNTIMES_STATIC_FALLBACK`). Before every
reference boot the runner removes the jobs-service job containers
(`label=managed-by=jobs-service`), their `job-*-workspace` volumes and the executor
runtimes (`label=openruntimes-executor=exc1`): they survive `compose down`, and a job
left from an earlier state makes the orchestrator refuse the next build of the same
deployment with 409 (the cause of `native_archive_submitted_for_functions` 409 in §17).

The reference seeder also loads `vcs-sql` installations (services loader) and
`site-logs-sql` / `function-executions-sql` records through `Appwrite\Execution\Store`.
Both sides run with `_APP_MAINTENANCE_RETENTION_EXECUTION=3155760000` so the
2026-01-01 records stay visible. The plan gains `vcs-sql:vcs-seed.jsonl`,
`site-logs-sql:site-logs.jsonl` and `function-executions-sql:function-executions.jsonl`.

### Evidence that builds work offline

`/tmp/opencode/cmp4-final2/partitions/p01/seed/install-reference.log`: five Node 22
functions (`function-event-runtime/program`, 593–594-byte `code.tar.gz`) and the two
static sites (`site-static-build/a`, 586 bytes; `b`, 359 bytes) built through the
orchestrator and reached `ready`; `installed 7 item(s): 7 build(s), 0 failed`.

What still cannot be built offline: a Next.js SSR site (`worker-ssr`). The reference
runs an SSR site through its framework server (`app/config/frameworks.php`, `nextjs`
`ssr` start command `bash helpers/next-js/server.sh`), which needs a Next.js build and
`npm install next`; the fixture ships a function-style handler. Those entries are
`reference: "skip"`, so the SSR scenarios of `worker-runtime`, `project-variables` and
`compute-runtime-metadata` remain a seed limit.

### Targeted run

Snapshot: candidate `46df479cc4` (bundle SHA-256 `0f7f4aeb…`, newer than every source
file), reference `f5ceb0b92ad128b13f81110b85f63d044d426654`, plan `ab-seed.plan`
(143 entries), 14 partitions of `ab-partitions.json`. Every install across the 14
partitions reached `ready` (`installed … 0 failed` in each
`partitions/*/seed/install-reference.log`); the three SSR entries were skipped.

```sh
set -a; . /tmp/opencode/parity.env; set +a
flock /tmp/opencode/ab-campaign.lock sg docker -c "env _APP_IMAGE=appwrite-parity _APP_VERSION=f5ceb0b9 \
  FULLBOARD_PARITY_TRACE_DIR=/tmp/opencode/cmp4-trace2 crates/fullboard/migration/run-ab-parity.sh \
  --out /tmp/opencode/cmp4-final2 --reference-dir /tmp/opencode/appwrite-reference \
  --reference-port 18080 --candidate-port 18787 --seed-plan crates/fullboard/migration/ab-seed.plan \
  --partitions crates/fullboard/migration/ab-partitions.json --reference-reset snapshot \
  --skip-candidate-build --health-timeout 600 --only <the 25 manifests below>"
```

**Result: 192 passed, 35 failed, 3 blocked of 230 scenarios** in 25 manifests; the
same manifests in §17 (`/tmp/opencode/ab-final-2`) gave 111 / 99 / 20. Eleven of them
now pass completely: `deployment-duplicates`, `deployment-downloads`,
`deployment-uploads`, `function-async`, `function-executions`, `function-sync`,
`legacy-deployment-downloads`, `native-build-results`, `native-build-uploads`,
`vcs-installations`, `compute-variables`. This is a candidate-versus-reference result,
not a parity claim. Evidence: `/tmp/opencode/cmp4-final2` and the traced bodies in
`/tmp/opencode/cmp4-trace2`, outside the repository.

Remaining failures, by cause:

- Seed limit (SSR, see above): `worker_ssr_domain`, `project_variables_site_*` (2),
  `compute_runtime_metadata_site_uses_its_runtime_and_deployment`.
- Environment: a runtime cannot reach the reference API at the endpoint it is given
  (`APPWRITE_FUNCTION_API_ENDPOINT` is `http://127.0.0.1/v1`, the runtime container's own
  loopback), so `compute-runtime-api` (2) fails on the reference with 500. The
  `compute-runtime-metadata` and `compute-descriptors` manifests assert the recipe
  environment (`_APP_DOMAIN=localhost`, region `migration-a` from the unmerged
  `runtime-metadata-projects.jsonl`, `_APP_SITES_RUNTIMES` with `node-24`), and
  `site-preview` (4) expects the recipe Console URL `http://console.proxy-sites.example.com`;
  the campaign runs with other values, and both sides agree with each other.
- Reference behaviour: the reference build rewrites the static HTML it serves (the
  served `index.html` of `site-static-build/a` lacks the fixture's final newline), so
  `site_static_spa_fallback` misses the fixture SHA-256; clearing the active deployment
  stores the current time in `deploymentCreatedAt` instead of the requested `''`
  (Functions/Sites `Deployments/Delete.php` write `''`; a reference bug, not copied);
  the reference runtime key carries no `iat`, so the fixture program reports
  `lifetime: null` where the manifest (and the candidate, whose token has `iat`)
  says 61, which blocks the three follow-up `runtime-keys` scenarios.
- Candidate gaps: the reference renders its HTML error view for router errors (branded
  404, preview `general_argument_invalid`, `function_execute_permission_missing`); the
  candidate's page is not byte-identical or is JSON (`site-static` 3, `site-preview` 1,
  `worker-runtime` 1). Scheduled executions keep the response body on the candidate;
  `Workers/Functions.php` never writes `responseBody`, so the reference stores `''`
  (`function-recurring` 2; the candidate proof `compute-runtime-proof.mjs` asserts the
  body, so the fix needs that assertion re-cited). Fulltext rule search matches one rule
  on the candidate and every `imported-*` rule on the reference (`proxy-rules` 2).
- Fixture: `site-logs.jsonl` names no `trigger`; the reference seeder records `http` (what
  the router writes), the candidate importer `''` (`site-logs` 3).
- Pending decision P-01 (hash masking): `function_event_create_user_with_dotted_id`.
- Manifest versus state: `compute-catalog` totals (2) count fewer deployments than
  `deployment-mutations-compute.jsonl` seeds (§14); `proxy_graphql_delete` expects 200
  where both sides answer 204.

## 19. Compute, sites and runtime answers after the fifth wave — 2026-11-27

Scope: the compute, sites and runtime manifests that §18 and the full run
`/tmp/opencode/ab-final-3` (candidate `caa46e4262`) left failing.

### Candidate changes

- **Reference error view.** `crates/fullboard/worker/src/static_sites/error_view.rs`
  renders `app/views/general/error.phtml` and `404.phtml` from the frozen files and
  minifies them exactly as `Utopia\Http\View::render()` does (View.php:215-268).
  Unit tests pin six renders whose length and SHA-256 come from the reference
  `View` class run with PHP 8.5; the static 404 equals the captured reference
  body (3,384 bytes). The page is answered wherever the reference answers it:
  every router error of a site or function domain (`router()` exceptions carry
  `view: $errorView`), `/_appwrite/authorize`, and any error of a request whose
  path is not a `/v1` route (general.php:1574-1592); a `/v1` path keeps the JSON
  model. A deployment's empty error body becomes the branded
  `proxy_error_override` page (general.php:756-768).
- **Reserved deployment domains.** `project::proxy::route_host` refuses the
  sites/functions base domains (403) and answers `rule_not_found` with the
  "Start with this domain" call to action for an unclaimed host under one, on
  every path (general.php:126-146). An unclaimed host under the sites domain
  therefore answers 404, not the Console redirect of an ordinary API host;
  `static-sites-proof.mjs` now configures `_APP_DOMAIN_SITES` and asserts it.
- **SPA fallback.** The reference static runtime (static-web-server
  `--page-fallback`) serves the fallback page with its surrounding whitespace
  trimmed (checked inside `openruntimes/static:v5-1`); the candidate does the
  same, the file itself is still served as stored.
- **Queued executions.** `Workers/Functions.php` never writes `responseBody`
  (lines 497-503, 800-815); asynchronous, scheduled and event executions now
  keep it empty. `compute-execution-proof.mjs` asserts the empty body.

### Harness and comparator

- `run-ab-parity.sh` gives the candidate the reference `.env` values of
  `_APP_FUNCTIONS_RUNTIMES`, `_APP_SITES_RUNTIMES`, `_APP_COMPUTE_CPUS` and
  `_APP_COMPUTE_MEMORY` (as it already did for `_APP_LIMIT_DATABASE_BATCH`); the
  runtime, framework and specification catalogues depend on them.
- `parity-http` accepts an `await_status_ms` budget up to 120 s (was 30 s): a
  `* * * * *` schedule runs once a minute, so a 30 s wait cannot always contain
  a run (`ab-final-3` recorded no reference run in time).
- `install-reference.php` stamps every schedule an install touched with a fresh
  `resourceUpdatedAt` after restoring the seeded documents. The running reference
  scheduler reads changed schedules by `resourceUpdatedAt >= last sync` every
  10 s and rereads all of them only every 300 s; restoring the seeded stamp hid
  the build's activation, so the reference ran no scheduled execution
  (`function-recurring`), as it did in `ab-final-3`.
- `ab-partitions.mjs --verify` accepts a chained `after` prerequisite (the
  generator already orders whole chains).
- With `--normalize-dev-errors`, `parity-http` removes from both HTML error
  pages the stack frames a development reference lists after `Error trace` and
  the console origin of absolute call-to-action links (each side links its own
  configured Console). Type, label, message, buttons and markup stay compared.

### Manifest and fixture changes, with their evidence

| Manifest / fixture | Change | Evidence |
|---|---|---|
| `site-preview.json` | Console redirect asserted by its query (`projectId`, `origin`, `path`) and a `/auth/preview?` path pattern, not by the recipe Console origin | general.php:321-330 (`$url . '/auth/preview?'`); captured reference `Location` `http://127.0.0.1:18080/console/auth/preview?...` |
| `site-preview.json`, `worker-runtime.json` | The authorize refusal and the guest-execution refusal are HTML pages (`content-type` pattern) | captured reference bodies (`/tmp/opencode/cmp4-trace2`), general.php:1574-1592 |
| `site-static.json` | SPA fallback SHA-256 of the trimmed page | captured reference body, 66 bytes |
| `function-recurring.json` | Wait 90 s instead of 30 s for a `* * * * *` run | the cron fires once a minute; 30 s cannot always contain a minute boundary |
| `proxy-rules.json` | Fulltext search returns the four `imported-*` rules; the GraphQL delete answers 204 | captured reference bodies; Resolvers.php:361-367 copies a sent resolver response |
| `runtime-keys.json`, `fixtures/runtime-key/` | The program reports whether the key expires within the timeout window from now, not `exp - iat` | the reference key carries no `iat` (general.php:436-443); both sides issue `exp = now + timeout + 60` |
| `compute-runtime-metadata.json` | `API_ENDPOINT` and region asserted by pattern | harness values (`_APP_DOMAIN`, unmerged project region) |
| `compute-descriptors.json`, `runtimes.json` | Expectations for the mirrored reference `.env` (`node-22`, 8 CPUs / 8 GB) | reference bodies; the fallback, source-order and host-limit behaviours stay proven by `runtimes-proof.mjs` |
| `compute-catalog.json` | Totals of the A/B plan's state (3 and 2 deployments) | captured reference bodies; `deployment-mutations-compute.jsonl` seeds them |
| `fixtures/site-logs.jsonl` | `trigger: http` | the reference seeder default and the router's value |
| `ab-programs.json` | `native-build-cleanup.json` runs after `native-build-results.json` | it deletes the deployments `native-build-uploads.json` creates |

### Not changed

- `deployment_mutation_*` (2): the reference stores the current time when its
  delete handlers write `deploymentCreatedAt => ''` (Utopia `DateTime::setTimezone()`
  turns `''` into now). Reference bug, not copied.
- `compute-runtime-api` (2): LIM-92, the reference runtime cannot reach its API.
- SSR (4): LIM-93, seed limit.
- `function_event_create_user_with_dotted_id`: product decision P-01 (password
  hash returned to keys), owned by the users work.

### Targeted run

Candidate `e624a5dd7f` plus the comparator cap and installer change above
(bundle built from the committed Worker sources, newer than every source file),
reference `f5ceb0b92ad128b13f81110b85f63d044d426654`, plan `ab-seed.plan`,
partitions `ab-partitions.json`. Nineteen manifests in one run
(`/tmp/opencode/cmp5-final`, traced bodies in `/tmp/opencode/cmp5-trace`);
`function-recurring.json` was rejected by the old 30 s cap there and ran again
alone after both harness fixes (`/tmp/opencode/cmp5-recurring`). Before is the
full run `/tmp/opencode/ab-final-3`. Passed / failed / blocked:

| Manifest | Before | After |
|---|---:|---:|
| `site-preview.json` | 4/5/0 | 9/0/0 |
| `site-static.json` | 13/4/0 | 17/0/0 |
| `runtime-keys.json` | 0/1/3 | 4/0/0 |
| `compute-runtime-metadata.json` | 0/3/0 | 2/1/0 |
| `compute-descriptors.json` | 2/3/0 | 5/0/0 |
| `proxy-rules.json` | 26/3/0 | 29/0/0 |
| `site-logs.json` | 6/3/0 | 9/0/0 |
| `compute-runtime-api.json` | 0/2/0 | 0/2/0 |
| `project-variables.json` | 19/2/0 | 19/2/0 |
| `deployment-mutations.json` | 16/2/0 | 16/2/0 |
| `compute-catalog.json` | 11/2/0 | 13/0/0 |
| `function-recurring.json` | 2/2/0 | 4/0/0 |
| `native-build-cleanup.json` | 2/2/0 | 4/0/0 |
| `runtimes.json` | 0/2/0 | 2/0/0 |
| `worker-runtime.json` | 4/2/0 | 5/1/0 |
| `function-events.json` | 8/1/0 | 8/1/0 |
| `console-bootstrap.json` (regression check) | 17/1/0 | 18/0/0 |
| `native-build-uploads.json`, `native-build-results.json` (prerequisites) | 6/0/0 | 6/0/0 |

The nine remaining failures are the ones listed under "Not changed": SSR seed
(4), `compute-runtime-api` environment (2), the `deploymentCreatedAt` reference
bug (2) and decision P-01 (1). This is a candidate-versus-reference result, not
a parity claim.

## 20. Final candidate — 2026-11-27

Frozen candidate `3dcefc20ea28d5f53ce1a53c8f6fb285063a1717` (bundle `build/index_bg.wasm`
SHA-256 `60fbacafbee45f78d87c6abcec3e6733fb2ba308110ae375f5cc8c0633bbff75`, 145 artifacts,
`verify-candidate` and `check-candidate` exit 0; see `candidate-freeze.md`). All owner
decisions of `product-decisions.md` are implemented.

**Full partitioned run** on `3bcc1007e5` (`/tmp/opencode/ab-final-5`): 3,023 scenarios,
2,989 passed, 31 failed, 3 blocked. The commits after it change the Okta domain validator, a
providers model, a host-only test seam and the platform-list schema-miss answer; they were
re-checked by targeted runs on the final bundles:

| Targeted run | Manifests | Result |
|---|---|---|
| `/tmp/opencode/ab-targeted-final` (`e8efed8973`) | project-oauth2, runtime-keys, migrations-jobs, graphql, database-schema-deletes | 106 / 107 (`graphql_batch` only) |
| `/tmp/opencode/ab-targeted-final2` (`3dcefc20ea`) | project-platforms, project-policies, project-keys | 161 / 161 |

The six failures of the full run in runtime-keys, migrations-jobs and database-schema-deletes
pass on a fresh rerun: they were reference-side races (runtime key issuance, the migration
worker picking the retried job, a deferred schema delete).

**Combined result: 2,996 of 3,023 scenarios pass; 106 of 124 manifests are fully green.**
The 27 remaining differences are all classified; none is an open candidate defect:

| Class | Scenarios |
|---|---|
| Reference bugs or unstable reference answers, not copied | `cascade_absent_node_s2`; restricted delete at commit answering 500 (`oneway_restrict_transaction_commit`, `relationship_delete_restrict_transaction_commit`, `relationship_peer_events_restrict_transaction_commit`); `relationship_update_duplicate` (500); `relationship_peer_events_deferred_*` ×3 (reference self-conflict); `oauth2_provider_start_wordpress` (class-name case); `session_refresh_mock_store`, `session_refresh_native_renews_without_exchange` (stale `$updatedAt`); `deployment_mutation_*` ×2 (`deploymentCreatedAt` turned into now); `notifications_missing` (literal `%s`); `org_key_create_member_denied` (empty role label); `graphql_batch` (object or array, unstable) |
| Owner decisions keeping the candidate behaviour | `storage_upload_policy_svg_*` ×3 (decision 4, LIM-89); `messaging_provider_smtp_private_literal` (decision 5, LIM-90) |
| Environment limits of the local recipe | SSR site build needs npm network (`worker_ssr_domain`, `project_variables_site_*` ×2, `compute_runtime_metadata_site_uses_its_runtime_and_deployment`; LIM-93); reference runtime cannot reach its own API (`runtime_*_reads_users_and_cannot_create_one` ×2; LIM-92) |
| Seed | `passkey_consume_imported_ceremony` (the reference also rejects the imported challenge) |

Candidate-only evidence on the frozen bundle family: local proof campaign 96 passed and the 3
remaining failures were stale proof expectations, fixed and re-run green
(`database-relation-join-proof`, `fuzz-http`, `http-core-proof`); Worker unit tests 285/285;
migration unit tests 113/113; Console screenshot lane 33/33 on the frozen bundle `60fbacaf…` (`/tmp/opencode/console-shots-final`).
This is the local campaign of RFC §3. It is not a deployment, and it does not prove network-
only behaviour (TLS edge, Spectrum, global propagation, real third-party delivery).

## 21. Environment and seed limits closed — 2026-11-27

Scope: the seven §20 differences classified as environment or seed limits (LIM-92, LIM-93 and
the imported passkey ceremony). The reference bugs and owner decisions of §20 are not touched,
and no Worker source changed: the bundle is the frozen `60fbacaf…`.

### Changes

- **SSR site build (LIM-93).** The build containers of the jobs-service run on the `appwrite`
  bridge network, which reaches the npm registry; the earlier "offline" premise did not hold on
  this machine. The three `worker-ssr` installs of `ab-programs.json` now carry
  `"framework": "nextjs"` instead of `reference: "skip"`. On the reference the runner stages the
  application `fixtures/site-framework/nextjs/` (Next.js 15.5.29, React 19.2.9, pinned by its
  `package-lock.json`; one route handler `app/[[...path]]/route.js`, `force-dynamic`) with
  `fixtures/<program>.nextjs.mjs` as its `handler.mjs`, and `install-reference.php` builds it
  with the framework's own adapter defaults (app/config/frameworks.php `nextjs` `ssr`:
  `npm install && npm run build`, output `./.next`), as Sites/Http/Deployments/Create.php
  stores them for an upload. The runtime image runs its `next-js/bundle.sh` and serves the build
  through `server-next-js.mjs`; the handlers read `process.env` per request, where the router
  puts `APPWRITE_SITE_*` and the project variables (general.php:520-560). Each handler mirrors
  the candidate's `<program>.worker.json`, which the candidate keeps.
- **Runtime API endpoint (LIM-92).** A manifest may set `_APP_DOMAIN` for its partition in
  `ab-programs.json` `environment`; both sides boot that partition with it, while the seed and
  the snapshot keep `127.0.0.1`. The generated `compose.runtime-api.yml` attaches the `appwrite`
  service (port 80, the `_APP_JOBS_ENDPOINT` host) to the executor's `runtimes` network under
  each declared value, as the frozen development overlay gives Traefik `appwrite.test` there;
  the network is declared external (the executor creates it unlabelled) and the runner creates
  it when missing. `compute-runtime-api.json` uses `api.parity.test`, so
  `APPWRITE_FUNCTION_API_ENDPOINT` is `http://api.parity.test/v1` on both sides; the reference
  router answers an unclaimed host as the API (general.php:139-155, router protection
  disabled), and the candidate routes its runtime's calls through the RuntimeGateway.
  `ab-partitions.mjs` treats a differing environment as a conflict (`global/environment`), so
  the manifest runs in its own partition (p13).
- **Imported passkey ceremony (seed).** `passkey-challenges.jsonl` was never in `ab-seed.plan`,
  so neither side held `historic-passkey-challenge`. The plan now loads it, and
  `seed-reference.php` writes it as `Challenges::issue()` stores a ceremony. The fixture was
  valid for the reference: its relying-party fingerprint is
  `sha256("localhost\nhttp://localhost\nhttps://localhost")`, what
  `Ceremony::fromProject()` computes for the project, and its state has the fields the library
  serializes.

### Targeted run

Candidate bundle `60fbacaf…` (newer than every Worker source), reference
`f5ceb0b92ad128b13f81110b85f63d044d426654`, plan `ab-seed.plan` (147 entries), partitions
`ab-partitions.json`; output `/tmp/opencode/envseed-final`, traced bodies
`/tmp/opencode/envseed-trace`. Each `worker-ssr` build reached `ready` (about 90 MB,
`partitions/{p02,p03,p16}/seed/install-reference.log`). Before is the full run
`/tmp/opencode/ab-final-5`. Passed / failed / blocked:

| Manifest | Before | After |
|---|---:|---:|
| `worker-runtime.json` | 5/1/0 | 6/0/0 |
| `project-variables.json` | 19/2/0 | 20/1/0 |
| `compute-runtime-metadata.json` | 2/1/0 | 3/0/0 |
| `compute-runtime-api.json` | 0/2/0 | 2/0/0 |
| `passkeys.json` | 49/1/0 | 50/0/0 |
| **Total** | 75/7/0 | 81/1/0 |

This is a candidate-versus-reference result, not a parity claim.

### Remaining difference: rotated variable on a warm site

`project_variables_site_reads_rotated_value` could not be observed before, because the
reference never served the site. Now it answers `inherited: true, rotated: false` on the
reference and `inherited: false, rotated: true` on the candidate. A variable update marks every
function and site `live: false` (Project/Http/Project/Variables/Update.php:117-123), and the
executor keeps a warm runtime with the environment it started with until it has been idle for
`_APP_COMPUTE_INACTIVE_THRESHOLD` (600 s in the reference `.env`). The site's runtime started
for `project_variables_site_uses_project_variables`, so the reference keeps the old value
until a redeploy or an idle stop, while the candidate's Worker reads the new value on the next
request. This is a behaviour choice, not an environment limit: the manifest was not changed and
it needs an owner decision (keep the candidate's immediate rotation, or serve the started
environment until redeploy).

## 22. Final status — 2026-11-27

Combining §20 with the closed environment and seed limits of §21: **3,002 of 3,023
scenarios pass and 110 of 124 manifests are fully green.** The 21 remaining differences are
all deliberate, none is an open candidate defect:

| Class | Scenarios |
|---|---|
| Reference bugs, not copied (owner decision 11) | 16, listed in §20 |
| Owner decisions keeping the candidate behaviour | SVG sanitizing ×3 (decision 4), SMTP private host ×1 (decision 5), immediate site variable rotation ×1 (decision 14) |

The final candidate is `7cd29deb17`; its 145 frozen artifacts are byte-identical to the
deployed freeze `3dcefc20ea` (only the migration lint and harness changed after it), so
production runs exactly the validated bundle (`production-deployment.md`).

## 23. After the load campaign and per-project storage — 2026-11-28

Candidate `7e85fbed72` (Rust bundle `a31e849ad0583d3e`, unchanged since `93a15ba4b6`; the
later commits change `entry.mjs`, `project_store.mjs`, migrations 0203–0204 and proofs). The
candidate runs `entry.mjs` with every project on D1 (`_APP_PROJECT_STORAGE` unset), so the A/B
run exercises the new router on its D1 path.

| Lane | Result |
|---|---|
| A/B, full (`/tmp/opencode/ab-final2`) | 2,997 / 3,023, 23 failed, 3 blocked |
| A/B, re-run of the three manifests with new differences (`proxy-compute-mutations`, `runtime-keys`, `database-schema-deletes`) | **61 / 61** |
| Local proof campaign | **102 passed, 0 failed** (82 manual, 3 skipped), including `project-store-proof`, `project-store-routing-proof`, `project-store-migration-proof` |
| Console screens (local) | **33 / 33** steps |

The new differences in the full run were all on the reference side and passed on re-run:
`runtime_key_*` (the reference runtime answered 500, so three dependent scenarios were
blocked), `schema_delete_relation_one_to_many_repeat` (the reference's worker had already
finished the first delete and answered 404), and a proxy rule's asynchronously written `logs`.
`graphql_batch` passed in this run. The remaining differences are the deliberate ones of §22.
