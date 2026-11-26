# Console against the local Worker

**Status: first end-to-end run, 2026-11-26.** Candidate-side only: no Cloudflare deployment
and no A/B comparison. This document records how the Console (`apps/console`) was started
against the Rust Worker and what that run found.

## 1. Setup

| Step | Command / value |
|---|---|
| Bun | 1.4.5 from the release archive (`bun-linux-x64`), invoked by absolute path |
| Dependencies | `bun install --frozen-lockfile` in `apps/console` (852 packages) |
| Console env | `VITE_APPWRITE_ENDPOINT=http://<host>:8787/v1`, `VITE_CONSOLE_PROFILE=self-hosted` in the git-ignored `.env` |
| Worker state | `wrangler d1 migrations apply ... --local --persist-to <state>` |
| Worker dev | `wrangler dev --config wrangler.dev-local.toml --local --persist-to <state> --port 8787 --ip 0.0.0.0` |
| Console dev | `bun run dev` (port 3000) |

`wrangler.dev-local.toml` is the tracked `wrangler.toml` without the `[build]` step, so the
prebuilt bundle is served as-is; it is git-ignored.

The Worker needs the host the browser uses in its allowed origins. `origin::deployment_hosts`
reads `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN` and `_APP_CONSOLE_URL`; with all three unset it only
allows `localhost`/`127.0.0.1` for loopback requests. The local config sets:

```toml
_APP_DOMAIN = "<host>"
_APP_CONSOLE_DOMAIN = "<host>"
_APP_CONSOLE_URL = "http://<host>:3000"
```

Without them an actual request from the Console is answered **403 `general_unknown_origin`**
without an `Access-Control-Allow-Origin` header (OPTIONS preflights are echoed regardless).

The first account is created on the `console` project seeded by migration `0001`:

```sh
curl -X POST http://<host>:8787/v1/account -H 'content-type: application/json' \
  -H 'x-appwrite-project: console' \
  -d '{"userId":"admin-local","email":"admin@local.test","password":"Password123!","name":"Local Admin"}'
```

## 2. Exercised

- Sign-in page, session creation, organization landing page.
- Organization project list with `select`/`equal`/`orderDesc`/`limit`/`offset`.
- Project creation through the Console dialog; dashboard with the usage cards.
- Database creation; the database's tables page; the CLI terminal panel.

The run is driven by Playwright against a headless Chrome, so it is repeatable; the screens are
not committed.

## 3. Bugs found and fixed

| Route | Symptom | Cause | Fix |
|---|---|---|---|
| `GET /v1/usage/gauges` (`interval` + `dimensions`) | 500 | the outer query repeated the inner select expressions, which reference `time_ms`/`dimensions` through a subquery that exposes neither, and used the whole `expr AS dN` strings as the outer aliases | outer projection names `bucket`, `d0..dN`, `value`; the aggregate failure cause is logged |
| `GET /v1/organization/projects` with `select` | 500 | the projection ran on the stored JSON (`id`/`display_name`) while the model uses `$id`/`name`, leaving an empty document | the list reads the raw row, rebuilds the project, and applies the select to the rebuilt model; the struct defaults fields a projection may omit |
| `GET /v1/organization/transfers` with `cursorAfter` | 500 | the cursor id was bound at `?1` before a fixed clause that already owns `?1..?3`, shifting every value and leaving one unused | the id is `?4` and the bindings follow the clause order |
| `GET /v1/project/videos/profiles` with `isNull`/`isNotNull`/`orderBy` on `name` | 400 invalid query | `name` was not declared in the list fields | `name` is declared |

## 4. Cloud-only endpoints the Console tolerates

These return 404 and have no route in the PHP reference, so the Worker does not implement
them: `GET /v1/console/plans`, `GET /v1/account/consents`,
`GET /v1/tablesdb/:databaseId/migrations`.

## 5. Limits

- Plain HTTP inside the tailnet. When the Console and the API share a host (different ports)
  the session cookies stay same-site; opening the Console by a different hostname than the API
  makes them cross-site and login may not stick.
- The local state lives under `/tmp`; a reboot discards accounts and projects.
- Nothing in this run is evidence about Cloudflare's managed services: the Worker still runs
  under Miniflare/workerd.