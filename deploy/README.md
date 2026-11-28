# Continuous deployment — Workers Builds

fullbase deploys with [Cloudflare Workers Builds](https://developers.cloudflare.com/workers/ci-cd/builds/):
each Cloudflare account watches one branch of `mabzadev/fullbase` and rebuilds on every push.

| Branch | Environment | Account | API (`fullbase`) | Console (`fullbase-admin`) |
|---|---|---|---|---|
| `dev` | development | Mabza | `api.mabza.dev` | `admin.mabza.dev` |
| `main` | production | Vocostar | `fullbase-api.vocostar.com` | `fullbase-admin.vocostar.com` |
| `main` | production | FullApp | `api.fullapp.dev` | `admin.fullapp.dev` |

Work lands on `dev` first; merging `dev` into `main` deploys production.
Each environment's public settings are in [`environments/`](environments/). Account IDs and
D1 database IDs are not stored anywhere in the repository: Workers Builds runs inside the
account, and `deploy-api.sh` looks up the `fullbase-platform` database by name.

## What a build does

| Worker | Build command | Deploy command |
|---|---|---|
| `fullbase` | `bash deploy/build-api.sh`: installs Rust 1.99.1, worker-build 0.8.7 and the pinned Wrangler, builds `crates/fullboard/worker/build/` | `bash deploy/deploy-api.sh`: renders [`wrangler.api.toml.in`](wrangler.api.toml.in), applies pending D1 migrations, deploys, checks `/v1/health/version` |
| `fullbase-admin` | `bash ../../deploy/build-admin.sh`: builds the Console SPA against the environment's API | `bash ../../deploy/deploy-admin.sh`: checks the endpoint baked into the shell, deploys the static assets |

A script refuses to run when the pushed branch is not the environment's branch, so a
misconfigured connection cannot deploy `dev` to production.

## Which version is deployed

Every deployment is tagged `<branch>-<commit12>` with the message `fullbase <branch> <commit>`.
Read it in the dashboard (**Workers & Pages → fullbase → Deployments**) or with:

```sh
npx wrangler deployments list --name fullbase
npx wrangler deployments list --name fullbase-admin
```

## Connection settings (one-time, per account)

In **Workers & Pages → fullbase → Settings → Build → Connect**, choose GitHub, the
`mabzadev/fullbase` repository, then:

| Setting | `fullbase` (API) | `fullbase-admin` (Console) |
|---|---|---|
| Branch | `dev` on Mabza, `main` on Vocostar and FullApp | same |
| Root directory | `/` | `apps/console` |
| Build command | `bash deploy/build-api.sh` | `bash ../../deploy/build-admin.sh` |
| Deploy command | `bash deploy/deploy-api.sh` | `bash ../../deploy/deploy-admin.sh` |
| Build variables | `FULLBASE_ENV` = `mabza`, `vocostar` or `fullapp`; `SKIP_DEPENDENCY_INSTALL` = `1` | `FULLBASE_ENV` = same value |
| Non-production branch builds | off | off |
| Build cache | on | on |

The build token needs, in addition to the default permissions, **D1: Edit** (migrations)
and **Queues: Edit** (the `fullbase-events` consumer).

## Runtime secrets

`_APP_OPENSSL_KEY_V1`, `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN`, `_APP_CONSOLE_URL` and
`_APP_CONSOLE_HOSTNAMES` are set once per account (`wrangler secret put`) and are kept by
every later deployment. Never rotate `_APP_OPENSSL_KEY_V1` without re-encrypting the data.

## Limits

A Workers Build stops after 20 minutes on 4 vCPU and 8 GB. The build cache only keeps npm and
bun packages, so every API build installs Rust and worker-build and compiles the whole Worker
with full LTO from scratch.
