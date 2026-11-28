# Product decisions — candidate vs reference behaviour

**Decided:** 2026-11-27 by the project owner, from the A/B run of candidate `b7fe5a7b2c`
(`docs/ab-parity.md` §19). Each item was a client-visible difference where the frozen
reference (`f5ceb0b92ad128b13f81110b85f63d044d426654`) and the candidate behaved differently
on purpose. "Align" means the candidate reproduces the reference; "keep" means the
candidate's behaviour stays and the difference is a documented, deliberate divergence.

| # | Topic | Reference behaviour | Decision | Consequence |
|---|---|---|---|---|
| 1 | `project-controls`: standard API key on a disabled service or protocol | The key is let through | **Align** | Disabling a service or protocol still blocks sessions and guests, not server keys |
| 2 | P-01: `password`, `hash`, `hashOptions` in `users` responses | Real credential material for any project key and console member (read-only keys included, `app/controllers/shared/api.php:388-394`); hidden under impersonation | **Align** | Export and migration tools can read the hashes, as on Appwrite. The decision first described read-only keys as hidden; the frozen reference shows them, and the candidate follows the reference |
| 3 | P-02: provider tokens on identities for an API key | Returned (hidden under impersonation) | **Align** | Server integrations reusing the OAuth token keep working |
| 4 | Upload policy: SVG content and corrupted PNG | SVG stored unsanitized; corrupted PNG accepted | **Hybrid**: accept corrupted PNG like the reference, **keep** SVG sanitizing | Stored-XSS protection stays; the SVG scenarios are a documented security divergence |
| 5 | SMTP provider on a private or loopback host | Accepted | **Keep** the refusal | Workers cannot reach private hosts; the refusal also prevents SSRF |
| 6 | P-21: `X-Fallback-Cookies` on browser-origin responses | Sent | **Align** | Web SDKs without third-party cookies keep their session |
| 7 | List cache (`ttl > 0`, `X-Appwrite-Cache`), including relationship selects | Cached, header `hit`/`miss` | **Align** | Same caching and header; related data may be stale for the TTL, as on the reference |
| 8 | Timestamp text | `+00:00` offset | **Align** on output (`+00:00` everywhere); storage unchanged | Clients comparing or strictly parsing date strings see the reference text |
| 9 | Upsert of a relationship list | Adds new links, never unlinks old ones (also in transactions and after rollback) | **Align** | Same resulting links after migration; `PATCH` updates keep replacing |
| 10 | No-op upsert `$updatedAt` | Restamped on Legacy and TablesDB, unchanged on DocumentsDB and VectorsDB | **Align** per database type | Same ordering by `$updatedAt` after migration |
| 11 | Reference bugs (500 answers, incomplete self-referential cascade, unformatted `%s` message, stale `$updatedAt` after session refresh, transaction self-conflict, `Wordpress` class-name case, empty role label, unstable GraphQL batch order) | Buggy answers | **Keep** the correct candidate answers (decided 2026-11-27) | Parity is complete except these documented reference bugs (`ab-parity.md` §20) |
| 12 | Auth e-mail sender (`AUTH_EMAIL_FROM`) | Configured per instance | **Not configured for now** | Mail-sending routes answer 503 until a verified Email Sending sender is set; no redeploy needed |
| 13 | Public hostnames | Per instance | **workers.dev**: API `fullboard.mbza.workers.dev`, Console on a second workers.dev subdomain | No custom domain for now |
| 14 | Project variable rotated while a site runs | The running site keeps the old environment until a redeploy or 600 s of inactivity (`Variables/Update.php:117-123` marks sites `live: false`) | **Keep** the candidate's immediate rotation (decided 2026-11-27) | A rotated or revoked value takes effect at once; `project_variables_site_reads_rotated_value` is a documented divergence |
| 15 | Storage of a project | One shared database | **One SQLite Durable Object per project** for every new project (decided 2026-11-28); the existing test projects were deleted rather than migrated | The load ceiling is per project (about 100–150 req/s of the k6 mix each) instead of about 60 req/s for the whole platform (`production-tests.md` §5.5–§5.7) |

Cloudflare publication was approved by the owner on 2026-11-27 (`production-deployment.md`).
