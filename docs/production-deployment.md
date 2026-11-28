# Production deployment — 2026-11-27

First deployment of the frozen candidate to Cloudflare, approved by the owner.

| | |
|---|---|
| Account | Mabza (`<account-id>`), Wrangler OAuth login (device grant) |
| Candidate | `3dcefc20ea28d5f53ce1a53c8f6fb285063a1717`, frozen and verified (`candidate-freeze.md`) |
| Bundle | `build/index_bg.wasm` SHA-256 `60fbacafbee45f78d87c6abcec3e6733fb2ba308110ae375f5cc8c0633bbff75` — deployed from the frozen candidate directory, not rebuilt |
| URL | https://api.mabza.dev (custom domain since 2026-11-28); https://fullboard.mbza.workers.dev stays reachable |
| Worker version | `b005ef0f-5c21-4160-9a0b-2a78ee00f87c` |
| D1 | `fullboard-platform` (`<d1-database-id>`), 132 migrations applied remotely |
| R2 | `fullboard-files`, `-functions`, `-sites`, `-builds`, `-avatars` |
| Queues | `fullboard-events`, DLQ `fullboard-events-dlq` (created first) |
| Durable Objects | `Realtime`, `MqttBroker` (SQLite-backed migrations `realtime-v1`, `mqtt-v1`) |
| Other bindings | `COMPUTE_LOADER` (Worker Loader), `AUTH_EMAIL` (Send Email), cron `* * * * *` |
| Secrets | `_APP_OPENSSL_KEY_V1` (fresh production key), `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN`, `_APP_CONSOLE_URL`, `_APP_CONSOLE_HOSTNAMES` (Console hostnames, see below); values kept in the operator's protected `~/.config/fullboard/production-secrets.json` (production config: `~/.config/fullboard/wrangler.production.toml`), never printed or committed |

**Configuration.** The tracked `crates/fullboard/worker/wrangler.toml` stays the frozen local
configuration. The deployment used a derived `wrangler.production.toml` in the candidate
directory that only adds `account_id`, sets `workers_dev = true`, drops `[build]` (the frozen
bundle is uploaded as-is) and replaces the `-local` resource names and the placeholder D1 id.

**Post-deploy checks.** `GET /v1/health/version` 200 (`2.7.2`); `GET /v1/locale` 200 with edge
geolocation; `GET /v1/locale/countries` 200; guest `GET /v1/account` and `/v1/health/db` 401
`general_unauthorized_scope`; HSTS, CORS and `X-Fallback-Cookies` exposure headers present.

**Configured on 2026-11-28 (owner decision):** `AUTH_EMAIL_FROM = no-reply@mabza.dev` and the
custom domains; see "Custom domains and e-mail" below.

**Rollback.** `wrangler rollback` to a previous version id from `wrangler deployments list
--config wrangler.production.toml`; the D1 schema is forward-only (fix-forward migrations).

## Redeployments — 2026-11-27

| Version | Candidate | Change | Record |
|---|---|---|---|
| `97eb9ca1-e60e-447c-9d78-c15f99ee81a2` | `7cdf6e007a` (frozen, verified; manifest `~/.config/fullboard/manifest-7cdf6e007a.json`) | email/URL row formats, console admins on user sessions and identities, queue consumer `max_batch_timeout = 1`, `retry_delay = 30`, `max_concurrency = 2` | `production-tests.md` §3 |
| `c19f3ae8-246d-46e5-81bf-2e096f1bcbd0` | `c4451ea98c` (same bundle, `wrangler.toml` only) | `max_concurrency = 20` | `production-tests.md` §3 |

| `6badd679`–`376f77b0` | `4cb740a430`, `591bb726b7` | k6 fixes: outbox claims (0202), per-batch outbox settlement, realtime close and lock, 503 on D1 overload, consumer bounds | `production-tests.md` §5 |
| `7dbe57a8`–`ab784d72` | `52ded75763`–`34c1bbe0c6` | per-project stores (0203, 0204), `_APP_PROJECT_STORAGE = "prefix:prod-load-"` | `production-tests.md` §5.5–§5.6 |
| `5b9f7350`, `953be2b2` | `e80be476a9`, latest | `_APP_PROJECT_STORAGE = "store"` (owner decision 15); per-project routing lookup | `production-tests.md` §5.7 |

Migrations 0202–0204 were applied remotely (135 in all). The production config carries the same consumer settings and `_APP_PROJECT_STORAGE`.

## Console — 2026-11-27

| | |
|---|---|
| URL | https://fullboard-console.mbza.workers.dev (`workers_dev = true`, owner decision 13) |
| Worker | `fullboard-console`, static assets only (no Worker script), version `7ad3e426-ca7e-41cc-ad7b-385c9338995c` |
| Source | `apps/console` at the commit recording this section, built with `CONSOLE_SPA=true` |
| Endpoint | `https://fullboard.mbza.workers.dev/v1`, self-hosted profile (`VITE_CONSOLE_PROFILE=self-hosted`, user verification, cookie banner, construction and pre-launch off, as in `candidate-screens.sh`) |
| API change | Secrets only, no code redeploy: `_APP_CONSOLE_DOMAIN` and `_APP_CONSOLE_HOSTNAMES` = `fullboard-console.mbza.workers.dev`, `_APP_CONSOLE_URL` = `https://fullboard-console.mbza.workers.dev`; API version after the secret change `d771d845-ded0-45a7-9819-63e1b2564857` (bundle unchanged) |

**Why a static SPA.** The TanStack Start SSR bundle (`dist/server`) is 10.6 MiB gzipped before
its `node_modules` imports, over the 10 MiB Worker limit, and the console routes (`_auth`,
`_protected`, `_public`) already declare `ssr: false`. `CONSOLE_SPA=true` in
`apps/console/vite.config.ts` prerenders only the TanStack SPA shell as `dist/client/index.html`;
`runtimeConfigMiddleware` stamps `window.__APP_CONFIG__` from the build environment into it.
`apps/console/wrangler.console.toml` serves `dist/client` with
`not_found_handling = "single-page-application"`, so every unknown path gets the shell and the
client router resolves it. The request middlewares of the Bun server do not run: the
self-hosted redirect to `/sign-in` is done client-side by `SelfHostedRouteRedirect`, and the
docs/marketing server functions are unavailable. The Bun server and Docker image are
unchanged (the flag is off by default). Two marketing videos over the 25 MiB asset limit are
excluded by the generated `.assetsignore`; hashed `/assets/*` get an immutable `_headers` rule.

**Redeploy.** The build environment is persisted, without secrets, in
`~/.config/fullboard/console.production.env` (account id and the public `VITE_*` values):

```sh
set -a; . ~/.config/fullboard/console.production.env; set +a
WRANGLER=<path to Wrangler 4.166.0> nice -n 10 apps/console/scripts/cloudflare-spa.sh --deploy
```

The script needs `apps/console/node_modules`; `WRANGLER` defaults to the Worker crate's pinned
Wrangler. Rollback: `wrangler rollback` with an earlier version id from
`wrangler deployments list --config apps/console/wrangler.console.toml`. The API's console
hostnames are in `production-secrets.json`; restoring the previous values means uploading
them with `wrangler secret bulk` (no code deploy).

**Session cookies and `X-Fallback-Cookies`.** `workers.dev` is a PRIVATE entry of the public
suffix list, so the registrable domain of both hosts is `mbza.workers.dev`: Console and API are
same-site. The reference's `domainVerification` therefore holds and, as on the reference
(owner decision 6, `session.rs` `fallback_allowed`), the API sends no `X-Fallback-Cookies` to
the Console. The session is the `a_session_console` cookie (`Domain=.fullboard.mbza.workers.dev`,
`SameSite=None`, `Secure`, `HttpOnly`), which browsers send on the Console's credentialed
requests because they are same-site; third-party-cookie blocking does not apply. Step 07 below
shows the browser sending that cookie from the Console origin with Chrome's third-party-cookie
phase-out enabled. A real sign-in was not run (the root account is the owner's), so the
`Set-Cookie` of a successful login is not yet observed on production.

**Checks (2026-11-27).** `curl`: `/`, `/sign-in`, `/sign-up` and an unknown path answer 200 with
the shell carrying the production endpoint and profile; `/assets/*.js` 200
`text/javascript`, `Cache-Control: public, max-age=31536000, immutable`. CORS from the Console
origin: preflight 204 with `Access-Control-Allow-Origin: https://fullboard-console.mbza.workers.dev`
and `Allow-Credentials: true`; guest `GET /v1/account` 401 `general_unauthorized_scope`; a
foreign origin 403 `general_unknown_origin`.

**Screenshots.** `apps/console/e2e/production-screens.spec.ts` with
`playwright.production.config.ts` drives the deployed Console. It is read-only: a route guard
aborts `POST /v1/account` and every session or token creation except one invalid-credentials
probe, and the run fails if one is attempted. Command (from `apps/console`):

```sh
PRODUCTION_SHOTS_DIR=/tmp/opencode/prod-console-shots \
  PRODUCTION_CHROMIUM=<chrome-headless-shell, when the pinned build is missing> \
  node node_modules/.bin/playwright test --config playwright.production.config.ts
```

Run of 2026-11-27: 7/7 steps passed; screenshots and `report.md` in
`/tmp/opencode/prod-console-shots/` (not tracked).

| Step | Evidence |
|---|---|
| 01 `GET /v1/health/version` | 200, `2.7.2` |
| 02 `GET /v1/locale` | 200 with edge geolocation |
| 03 guest on `/` | redirected to `/sign-in`; `__APP_CONFIG__` has the production endpoint and the self-hosted profile |
| 04 sign-in page | rendered; browser `fetch` from the Console origin: `/v1/locale` 200, `/v1/account` 401 |
| 05 invalid credentials | `POST /v1/account/sessions/email` 401 `user_invalid_credentials`, message shown |
| 06 sign-up form | rendered with editable fields; not filled, not submitted |
| 07 session cookie | the API cookie is sent from the Console origin (third-party cookies blocked); 401 for the unknown session, no `X-Fallback-Cookies` |

This is candidate evidence on production, not a parity claim.

## Custom domains and e-mail — 2026-11-28

Owner decision: the account's `mabza.dev` zone carries the API, the Console and the auth e-mails.

| Item | Setting |
|---|---|
| API | Worker custom domain `api.mabza.dev` → `fullboard` (also in the production config's `routes`); `fullboard.mbza.workers.dev` stays reachable |
| Console | Worker custom domain `console.mabza.dev` → `fullboard-console`, rebuilt with `VITE_APPWRITE_ENDPOINT=https://api.mabza.dev/v1` |
| API secrets | `_APP_DOMAIN=api.mabza.dev`, `_APP_CONSOLE_DOMAIN=console.mabza.dev`, `_APP_CONSOLE_URL=https://console.mabza.dev`, `_APP_CONSOLE_HOSTNAMES=console.mabza.dev,fullboard-console.mbza.workers.dev` |
| E-mail | Cloudflare Email Service sending domain `mabza.dev` (DKIM `cf-bounce`, return path `cf-bounce.mabza.dev`, DMARC `p=reject`; DNS status without error); recipient mode `arbitrary`, 1,000 a day at start; `AUTH_EMAIL_FROM = no-reply@mabza.dev` on the existing `AUTH_EMAIL` binding |

Checks after the change: CORS preflight from `https://console.mabza.dev` 204 with credentials;
API smoke **86/86** against `api.mabza.dev`; Console journeys 6/6 with 33 screenshots on
`console.mabza.dev` (realtime on `wss://api.mabza.dev`, `/tmp/opencode/prod-domain-2029/console/`);
a password-recovery e-mail for the Console account was delivered by the minute Cron and counted
by Cloudflare Email Sending (`sent: 1`): the token row reads `delivery_state = sent` after one
attempt, and Cloudflare's stored message has `From: no-reply@mabza.dev`, `Subject: Password Reset
for console`, sent 2026-11-28 20:44:07 UTC. Receipt in the owner's mailbox is for the owner to
confirm.

