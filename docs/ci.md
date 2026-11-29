# CI — Rust Worker

`.github/workflows/rust-worker.yml` builds the Rust Worker in
`crates/fullboard/worker` and tests the foundation crates it sits on. It runs
entirely locally on a GitHub-hosted runner: it reads no Cloudflare credential,
creates no remote resource and deploys nothing.

> **2026-11-29:** the workflows inherited from Appwrite were removed from
> `mabzadev/fullbase`, `ci.yml` included: they targeted Appwrite's private
> `gcrunner` runners (jobs queued forever), its image registry, its mirrors and
> its Cloud console. The GitHub workflows left are `rust-worker.yml`,
> `console.yml` and `codeql-analysis.yml`, on `main` and `dev`. Deployment is
> not a GitHub workflow: see [deploy/README.md](../deploy/README.md). The
> `ci.yml` sections below describe the removed workflow; the Extension and
> PHP E2E suites now run only locally.

## Jobs

| Job | What it proves | Timeout |
|---|---|---|
| `Foundation crates` | `cargo test --offline` passes for `utopia-auth`, `utopia-validators`, `utopia-image`, `utopia-locale`, `utopia-emails`, `utopia-domains`, `utopia-dsn`, `utopia-user-agent` and `php-std`; `cargo check -p fullboard-worker` compiles the worker for the host | 45 min |
| `Worker bundle` | `worker-build --profile worker --out-dir build -- --locked` produces `build/index.js` + `build/index_bg.wasm`; the 113 D1 migrations apply to a fresh local state; `crates/fullboard/migration/fixtures/health-proof.mjs` passes against that state and bundle | 60 min |

Pinned versions: Rust `1.99.1` with `wasm32-unknown-unknown`, worker-build
`0.8.7`, Wrangler `4.166.0` (from `crates/fullboard/worker/package-lock.json`).
The workflow asserts the installed Wrangler equals the version declared in
`crates/fullboard/worker/package.json`.

Both jobs warm the Cargo registry with `cargo fetch --locked` before the
`--offline` steps, so a cold Actions cache does not break the offline build.
`worker-build` downloads its own `wasm-bindgen`, `wasm-opt` and `esbuild` on
first use; `~/.cache/worker-build` is cached separately.

## Triggers

- `pull_request` and pushes to `main` or `*.x`, filtered to `crates/**`,
  `Cargo.toml`, `Cargo.lock`, `.cargo/**`, the files
  `crates/fullboard/worker/build.rs` parses (`app/config/**`,
  `app/controllers/**`, `app/init/models.php`, `packages/auth/**`,
  `src/Appwrite/Platform/Modules/**`, `src/Appwrite/Utopia/Response.php` and
  `src/Appwrite/Utopia/Response/**`) and the workflow itself;
- `workflow_dispatch` runs both jobs unconditionally.

## Caches and isolation

| Cache | Key |
|---|---|
| Cargo registry, git checkouts and the foundation target dir | `rust-worker-foundation-<os>-<Cargo.lock>-<crates>` |
| Cargo registry, git checkouts and the wasm target dir | `rust-worker-wasm-<os>-<Cargo.lock>-<crates>` |
| `worker-build` binary | `rust-worker-build-<os>-0.8.7` |
| `worker-build` downloaded binaries | `rust-worker-build-binaries-<os>-<Cargo.lock>` |
| `crates/fullboard/worker/node_modules` | `rust-worker-node-<os>-<package-lock.json>` |

`CARGO_TARGET_DIR` points under `$RUNNER_TEMP`, outside the workspace and away
from the `target` directory cached by the `Packages / Extension` and `Extension`
jobs in `ci.yml`, so the three never share or overwrite a target directory.

## Local reproduction

```sh
rustup toolchain install 1.99.1 --profile minimal --target wasm32-unknown-unknown
rustup run 1.99.1 rustc --version
cargo fetch --locked
cargo fetch --locked --target wasm32-unknown-unknown

cargo test --locked --offline \
  -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale \
  -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent \
  -p php-std
cargo check --locked --offline -p fullboard-worker

cargo install worker-build --version 0.8.7 --locked
cd crates/fullboard/worker
npm ci --no-audit --no-fund
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf /tmp/fullboard-ci-state
CI=1 NO_COLOR=1 WRANGLER_SEND_METRICS=false \
  ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-ci-state --config wrangler.toml

cd ../../..
node crates/fullboard/migration/fixtures/health-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-ci-state/v3
```

The proof prints one JSON line (`suite`, `scope`, `status`, `scenarios`). In CI
it is written to `$RUNNER_TEMP/worker-proof/health-proof.log`, next to
`migrations.log`, and uploaded as the `rust-worker-proof` artifact (7 days).
The upload also runs after a failure, so a partial log survives.

The build reads PHP sources and configuration (`build.rs` uses tree-sitter, not
PHP): run it from a full checkout, not from `crates/` alone.

## Why `.github/ci/e2e.json` has no Worker entry

That map does not describe workflows. Every `services[]` entry becomes a matrix
row of `Tests / E2E` in `ci.yml`: a Docker Compose stack plus the PHP suite in
`tests/e2e/Services/<name>`. It has no runner for a standalone Rust job, and a
Worker row would demand a PHP suite and a Compose profile that do not exist.

The map already claims Worker changes: `crates/**` is in both `paths.checks`
and `paths.extension`, so a Worker change runs the server/Extension lanes
rather than falling through to `all`. The Rust Worker lane is therefore a
separate workflow, and `rust-worker.yml` is not added to the e2e map.

## What remains manual

- **Formatting and lints.** `cargo fmt --all --check` and `cargo clippy` stay in
  the `Extension` job in `ci.yml`, which runs them over the whole workspace;
  this workflow only tests and builds.
- **A/B parity.** `parity-http`, `parity-realtime` and the registered manifests
  need a reference endpoint and a candidate endpoint. CI has neither, so the
  workflow cannot claim parity; it only proves the candidate builds and one
  health slice runs. See [local-campaign.md](local-campaign.md).
- **The full local campaign.** `crates/fullboard/migration/run-local-campaign.sh`
  runs 39 automated Miniflare proofs (plus 68 manual ones) against a bundle and
  a state. That is deliberately not in this workflow: it is long, and
  `health-proof.mjs` is the cheap smoke proof that exercises the bundle, D1, R2
  and the Realtime Durable Object.
- **Cloudflare deploy.** Creating the D1 database, queues, R2 buckets, Durable
  Objects, the Worker Loader allowlist, `_APP_OPENSSL_KEY_V1`, `AUTH_EMAIL_FROM`
  and the ingress route stays an operator step. The workflow has no
  `CLOUDFLARE_API_TOKEN`, no `wrangler deploy` and no `--remote` command. See
  [deployment.md](deployment.md).
- **Bundle size and remote limits.** The wasm bundle is over the 3 MiB free-plan
  limit (about 5.7 MiB gzip at the last measurement in `deployment.md`); CI
  builds it but does not upload it, so a paid-plan check stays manual.