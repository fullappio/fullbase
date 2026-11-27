# Production deployment — 2026-11-27

First deployment of the frozen candidate to Cloudflare, approved by the owner.

| | |
|---|---|
| Account | Mabza (`<account-id>`), Wrangler OAuth login (device grant) |
| Candidate | `3dcefc20ea28d5f53ce1a53c8f6fb285063a1717`, frozen and verified (`candidate-freeze.md`) |
| Bundle | `build/index_bg.wasm` SHA-256 `60fbacafbee45f78d87c6abcec3e6733fb2ba308110ae375f5cc8c0633bbff75` — deployed from the frozen candidate directory, not rebuilt |
| URL | https://fullboard.mbza.workers.dev (`workers_dev = true`, no custom domain yet) |
| Worker version | `b005ef0f-5c21-4160-9a0b-2a78ee00f87c` |
| D1 | `fullboard-platform` (`<d1-database-id>`), 132 migrations applied remotely |
| R2 | `fullboard-files`, `-functions`, `-sites`, `-builds`, `-avatars` |
| Queues | `fullboard-events`, DLQ `fullboard-events-dlq` (created first) |
| Durable Objects | `Realtime`, `MqttBroker` (SQLite-backed migrations `realtime-v1`, `mqtt-v1`) |
| Other bindings | `COMPUTE_LOADER` (Worker Loader), `AUTH_EMAIL` (Send Email), cron `* * * * *` |
| Secrets | `_APP_OPENSSL_KEY_V1` (fresh production key), `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN`, `_APP_CONSOLE_URL`; values kept in the operator's protected `~/.config/fullboard/production-secrets.json` (production config: `~/.config/fullboard/wrangler.production.toml`), never printed or committed |

**Configuration.** The tracked `crates/fullboard/worker/wrangler.toml` stays the frozen local
configuration. The deployment used a derived `wrangler.production.toml` in the candidate
directory that only adds `account_id`, sets `workers_dev = true`, drops `[build]` (the frozen
bundle is uploaded as-is) and replaces the `-local` resource names and the placeholder D1 id.

**Post-deploy checks.** `GET /v1/health/version` 200 (`2.7.2`); `GET /v1/locale` 200 with edge
geolocation; `GET /v1/locale/countries` 200; guest `GET /v1/account` and `/v1/health/db` 401
`general_unauthorized_scope`; HSTS, CORS and `X-Fallback-Cookies` exposure headers present.

**Not configured yet (owner decisions):** `AUTH_EMAIL_FROM` (mail routes answer 503 until a
verified Email Sending sender is set), a custom domain, and the Console app deployment
(`apps/console` ships separately). The console accepts one root account: the first sign-up on
the public URL becomes the owner, so the owner should sign up immediately.

**Rollback.** `wrangler rollback` to a previous version id from `wrangler deployments list
--config wrangler.production.toml`; the D1 schema is forward-only (fix-forward migrations).
