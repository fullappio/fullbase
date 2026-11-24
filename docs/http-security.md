# HTTP Security Headers — Rust Worker Audit

- **Date:** 2026-11-24
- **Scope:** `crates/fullboard/worker/src/{lib.rs,http.rs,cors.rs,realtime.rs,mqtt.rs,s3.rs,static_sites.rs,static_sites/**,storage/files/**,avatars/**,console/**,graphql.rs,compute_runtime.rs,project/proxy.rs,project/compute/downloads.rs,videos/**}`
- **Reference:** the PHP implementation in `app/controllers/general.php`, `app/controllers/shared/api.php`, `src/Appwrite/Network/Cors.php`, `src/Appwrite/Platform/Modules/{S3,Storage,Console}`, and `app/config/storage/mimes.php`
- **Method:** static, read-only source review. No Rust, configuration, RFC or existing document was changed. No tests, containers, network calls or external services were run.
- **Snapshot:** the working tree was being edited while this audit was taken. Findings cite the state observed at 2026-11-24 22:20 UTC; line numbers can drift by a few lines in later edits.
- **Response paths inventoried:** **46** (counting separately every path whose header policy is constructed by different code).

Severity labels:

- **High** — confidentiality/integrity failure, or a security control that is provably absent with a realistic deployment.
- **Medium** — exploitable under stated preconditions, or a significant defense-in-depth gap.
- **Low** — hardening, information leak, compatibility or availability issue with limited direct impact.
- **Conditional** — impact depends on deployment/edge configuration that cannot be established statically.
- **Parity** — behavior matches the PHP reference; still worth fixing against the modern browser baseline.

---

## Executive summary

The Worker reproduces the reference's **main-path baseline** exactly: `Server: Appwrite`, `X-Content-Type-Options: nosniff`, `Strict-Transport-Security: max-age=10886400` on HTTPS, and CORS headers with `Vary: Origin`. The reference does **not** send CSP, `Referrer-Policy`, `Permissions-Policy`, `X-Frame-Options`, COOP/COEP/CORP or a default `Cache-Control` on API responses, so most "missing modern header" items are parity gaps, not port regressions.

The port-specific gaps are elsewhere:

1. **Custom domains and protocol upgrades bypass the one global header hook.** Static sites, function domains, proxy redirects and MQTT/WebSocket handshakes return before `cors.apply()`; static 404/405/redirect responses never receive the baseline.
2. **Cookies are broader than a modern baseline.** Session cookies use `Domain=.<host>` and `SameSite=None` unconditionally, the legacy duplicate has no `SameSite`, and `Secure` depends on the observed URL scheme. On plain HTTP the modern browser rejects the primary cookie and the legacy cookie becomes the effective credential.
3. **Preflight is universal.** Any well-formed `Origin` is reflected with `Access-Control-Allow-Credentials: true`; the actual request is still denied, but this violates the reference's own "no wildcard origin with credentials" invariant.
4. **MQTT has no Origin check**, while realtime does.
5. **Authenticated JSON and S3 XML responses have no default private/no-store policy**, and `Vary` covers only `Origin`, not `Cookie`, `Authorization` or the Appwrite project/key headers.
6. **One remaining inline SVG surface (notification tracking) has no CSP**, unlike avatar/storage/S3 SVG handling.

---

## 1. Global header baseline

### 1.1 Main dispatch

`fetch()` in `crates/fullboard/worker/src/lib.rs:73-118` sends every response that reaches `dispatch()` through `Cors::apply()` (`cors.rs:73-98`). The resulting baseline is:

| Header | Value | Source |
|---|---|---|
| `Server` | `Appwrite` | `cors.rs:90` |
| `Access-Control-Allow-Methods` | `GET, POST, PUT, PATCH, DELETE` | `cors.rs:75` |
| `Access-Control-Allow-Headers` | static allow-list | `cors.rs:9-18` |
| `Access-Control-Expose-Headers` | `X-Appwrite-Session, X-Fallback-Cookies` | `cors.rs:77` |
| `Access-Control-Allow-Credentials` | `true` | `cors.rs:78` |
| `Access-Control-Max-Age` | `86400` | `cors.rs:79` |
| `Access-Control-Allow-Origin` | reflected origin when allow-listed, otherwise deleted | `cors.rs:80-84` |
| `Vary` | existing values plus `Origin` | `cors.rs:85-89` |
| `X-Content-Type-Options` | `nosniff` | `cors.rs:91-92` |
| `Strict-Transport-Security` | `max-age=10886400` (126 days), HTTPS only | `cors.rs:93-95` |

`Cors::apply()` does **not** add CSP, `Referrer-Policy`, `Permissions-Policy`, `X-Frame-Options`, `frame-ancestors`, COOP/COEP/CORP or `Cache-Control`. Those are per-handler or absent.

### 1.2 Early-return paths

These paths return before the global hook and therefore lack the main-path baseline unless their handler adds headers itself:

| Path | Return site | Baseline? |
|---|---|---|
| Custom-domain proxy (`route_host`) | `lib.rs:76-80` | No |
| MQTT WebSocket / MQTT rejection | `lib.rs:81-83` | No |
| Realtime WebSocket upgrade | `lib.rs:87-89` | No |
| CORS preflight | `lib.rs:84-86` | `Cors::preflight()` only; no HSTS/nosniff by design |
| Realtime 426 (non-upgrade) | `lib.rs:90-101` → `realtime.rs:228-231` | Yes, main path |
| MQTT 426 (non-upgrade) | `lib.rs:81-83` → `mqtt.rs:80-87` | No |
| Route-host / MQTT / realtime 500 | `lib.rs:79`, `82`, `88` | No |
| Worker runtime 500 / trap | platform behavior | No |

`Cors::preflight()` (`cors.rs:64-71`) is deliberately outside the project host lookup: it reflects any well-formed origin (see finding 7).

### 1.3 Reference vs browser baseline

| Header | PHP reference | Rust main path | Assessment |
|---|---|---|---|
| `X-Content-Type-Options` | `nosniff` (`general.php:1211-1213`, S3 `Init.php:68-70`) | `nosniff` (`cors.rs:92`) | Parity |
| `Strict-Transport-Security` | `max-age=10886400` on HTTPS (`general.php:1215-1218`) | same (`cors.rs:93-95`) | Parity; hardening gaps |
| `Content-Security-Policy` | only storage files/S3 objects, avatar SVG | same, except notification SVG | One gap |
| `Referrer-Policy` | none | only static preview | Modern-baseline gap |
| `Permissions-Policy` | none | none | Modern-baseline gap |
| `X-Frame-Options` | console web only (`Console/Http/Init/Web.php:24-28`) | console redirects/`/versions` only | Parity; no `frame-ancestors` |
| COOP/COEP/CORP | none | none | Not a JSON requirement |
| Default `Cache-Control` | none on JSON | none on JSON/S3 XML | Conditional cache risk |
| Cookie attributes | `SameSite=None`, `Domain=.host`, `Secure` on HTTPS | same convention, plus legacy cookie | Parity; modern-browser risk |

Rust is **stronger** than the reference in several places: storage view/download uses `private, no-store` instead of a 45-day private cache (`storage/files/delivery.rs:199`), avatar favicon SVG has `default-src 'none'; sandbox` (`avatars/generated.rs:481-489`), S3 objects force attachment for non-inline MIME and SVG (`s3.rs:1031-1042`), and static preview redirects set `Referrer-Policy: no-referrer` (`static_sites/preview.rs:136-142`).

### 1.4 Active-content boundary

Static sites and function custom domains are **intentional active-content hosting surfaces**. Static assets are served with the manifest's `Content-Type` (including `text/html` and `image/svg+xml`) and no CSP (`static_sites/delivery.rs:79-84`); function domains return guest-controlled HTML/JS (`compute_runtime.rs:181-198`). The preview deployment also injects an inline `<script>` banner into every HTML page (`static_sites/preview_banner.html:158-168`), so a platform CSP would either need to allow that script or the banner would need to move to a separate file.

That model is safe only while user content is on an origin that cannot read platform cookies or reach the API with ambient credentials. If a site/function host is a subdomain of the API host **and** the session cookie uses `Domain=.<host>` (finding 3), the browser sends the cookie to that host; `HttpOnly` stops site JavaScript from reading it, and the Worker strips `a_session_*`/`a_jwt_console` before user code, but the cookie is still exposed to every server-side handler and to CSRF/cookie-tossing (a sibling subdomain can set a same-name cookie for the parent domain). The same concern applies if `_APP_DOMAIN_SITES`/a custom domain aliases the API or console host. This is **deployment-dependent** and belongs in the release checklist (§4, item 4).

---

## 2. Response-path inventory (46)

Legend: **CT** = `Content-Type`; **CC** = `Cache-Control`; **CD** = `Content-Disposition`; **base** = the main-path baseline in §1.1; **early** = returned before `cors.apply()`; **own** = set by the handler in addition to / instead of base.

| # | Response path | Handler | CT | CC | Headers / notes |
|---|---|---|---|---|---|
| 1 | REST JSON success | `http.rs:42-45` | `application/json; charset=UTF-8` | — | base |
| 2 | REST 201/204 success | many handlers; `Response::empty()` | — | — (some set `private, no-store`) | base; no body |
| 3 | REST error JSON | `http.rs:56-71` | `application/json; charset=UTF-8` | `no-cache, no-store, must-revalidate`; `Expires: 0`; `Pragma: no-cache` | base |
| 4 | CORS preflight | `cors.rs:64-70` | — | — | `Allow-Methods/Headers/Credentials/Max-Age`, reflected ACAO, `Vary: Origin`, `Server`; no HSTS/nosniff |
| 5 | CORS denial 403 | `lib.rs:92-94` | JSON | no-store (error) | base minus ACAO |
| 6 | GraphQL JSON envelope | `graphql.rs:120-133` | JSON | none unless an inner cookie/private effect set it | base |
| 7 | GraphQL binary/redirect passthrough | `graphql.rs:98-118` | inner handler CT | inner | copies inner headers/CSP/CD/cookies; base; `X-Fallback-Cookies` |
| 8 | Realtime WS 101 | `realtime.rs:431-442` | — | — | **early**; Origin checked (`realtime.rs:378`); no HSTS/nosniff |
| 9 | Realtime refusal 101 + frame | `realtime.rs:1272-1277` | — | — | **early**; JSON error frame after upgrade |
| 10 | Realtime 426 | `realtime.rs:228-231` | JSON | no-store | base (main path) |
| 11 | MQTT WS 101 | `mqtt.rs:110-118` | — | — | **early**; only `Sec-WebSocket-Protocol: mqtt`; **no Origin check** |
| 12 | MQTT 426 | `mqtt.rs:80-87` | JSON | no-store | **early**; no base |
| 13 | MQTT DO 404/503 | `mqtt.rs:99-105` | `text/plain` (platform) | — | **early**; no base |
| 14 | Storage file view 200/206 | `storage/files/delivery.rs:195-205` | stored MIME if inline-listed, else `text/plain` | `private, no-store` | **own** `nosniff`, CSP `script-src 'none'`, CD `inline` (attachment for SVG); no XFO/referrer; base adds `Vary`/HSTS |
| 15 | Storage file download 200/206 | `storage/files/delivery.rs:182,201-202` | stored MIME | `private, no-store` | **own** `nosniff`, CSP `sandbox; script-src 'none'`, CD `attachment`; base |
| 16 | Storage range 416 | `storage/files/delivery.rs:28-41` | JSON | no-store | `Content-Range`; base |
| 17 | Storage preview | `storage/files/preview.rs:168-176` | `image/*` output | `private, no-store`; `Vary: Accept` when negotiated | **own** `nosniff`; no CSP/CD/XFO; base |
| 18 | Storage metadata/mutation JSON/204 | `storage/files.rs`, `storage/buckets.rs`, `storage.rs` | JSON/— | mostly none; `private, no-store` on token-like responses | base |
| 19 | Storage tokens / push | `storage/tokens.rs:402-405`, `storage/files.rs:298-302` | JSON / file MIME | token JSON `private, no-store`; push 200/206 `private, max-age=3888000` | token JSON base; push **own** CD from file delivery |
| 20 | S3 XML success | `s3.rs:1772-1776` | `application/xml` | — | base |
| 21 | S3 XML error | `s3.rs:1782-1789` | `application/xml` | — | base; `Resource` echoes path/query |
| 22 | S3 object 200/206 | `s3.rs:840-977` | stored or `response-content-type` | user metadata / `response-cache-control` / — | **own** `nosniff`, CSP `script-src 'none'`, CD forced attachment for non-inline/SVG; ETag, `Accept-Ranges`; base |
| 23 | S3 304 / 416 | `s3.rs:853-857`, `870-878` | object MIME / `application/xml` | user metadata | 304 has ETag/content headers; 416 XML error; base |
| 24 | Static asset 200/206 | `static_sites/delivery.rs:75-84` | manifest `content_type` | `public, max-age=0, must-revalidate`; `CDN-Cache-Control: no-store` | **early**; **own** `nosniff`, ETag, Last-Modified, `Accept-Ranges`; no CSP/XFO/referrer |
| 25 | Static 304 | `static_sites/delivery.rs:29-33,137-144` | — | same as #24 | **early**; ETag/Last-Modified; no CT/nosniff (no body) |
| 26 | Static 404 HTML | `static_sites.rs:219-227` | `text/html; charset=utf-8` | `public, max-age=0, must-revalidate`; CDN no-store | **early**; no nosniff/CSP/XFO/HSTS |
| 27 | Static 405 / OPTIONS | `static_sites.rs:100-111` | — | same as #26 | **early**; `Allow`, `Accept-Ranges`; no base |
| 28 | Static directory redirect 308 | `static_sites.rs:169-174,229-234` | — | same as #26 | **early**; `Location`; no base |
| 29 | Static preview console redirect 302 | `static_sites/preview.rs:111-130` | — | `no-store, no-cache...`; CDN no-store; `Pragma` | **early**; `Referrer-Policy: no-referrer`; no HSTS/nosniff |
| 30 | Static preview JWT exchange 302/400 | `static_sites/preview.rs:69-108` | — / JSON | private no-store + no-referrer | **early**; `Set-Cookie` preview token |
| 31 | Static platform errors 404/503/400 | `static_sites.rs:36-37,63-67,71-73,87-89` | JSON | no-store (error) | **early**; no nosniff/HSTS/CORS |
| 32 | Proxy custom-domain redirect | `project/proxy.rs:529-537` | — | `private, no-store` | **early**; `Location`; no base |
| 33 | Function custom-domain execution | `compute_runtime.rs:99-127,181-198` | user code | user code + `CDN-Cache-Control: no-store` | **early**; user headers; session cookies stripped (`compute_runtime.rs:294-322`) |
| 34 | Force HTTPS 302/426 | `compute_runtime.rs:129-150` | — / JSON | 302 only `CDN-Cache-Control: no-store`; 426 no-store | **early**; `Location`; no HSTS on HTTP (correct) and no nosniff on 426 |
| 35 | Deployment download | `project/compute/downloads.rs:93-104` | `application/gzip` / `application/octet-stream` | `private, max-age=3888000` (45 days) | **own** CD attachment; base |
| 36 | Console redirect 302 | `console/redirects.rs:73-75` | — | — | **own** `X-Frame-Options: SAMEORIGIN`, `X-XSS-Protection`, `X-UA-Compatible`; base; no CSP/referrer |
| 37 | Console JSON / web headers / alerts | `console.rs:63-93,98-110`, `console/alerts.rs:123-131` | JSON | some `private, no-store` | `/versions` and redirects get `web_headers`; alerts no-store; base |
| 38 | Console email templates | `console/templates.rs:108-117` | JSON | — | base; HTML template string inside JSON |
| 39 | Video artifacts / captions | `videos/storage.rs:281-303`, `playback.rs:883-897` | `video/*`, `image/*`, `text/vtt`, `application/x-mpegurl`, `application/dash+xml` | manifests `no-store`; captions `private, max-age=300`; thumbnails `private, max-age=2592000`; segments `private, max-age=31536000, immutable` | base (nosniff/HSTS); no CSP/CD |
| 40 | Avatar generated raster/SVG/QR | `avatars/generated.rs:1089-1095`, `481-489`, `674-688` | `image/png`, `image/svg+xml` | public month/six weeks; `Vary: Accept` when negotiated | **own** nosniff; SVG gets CSP `default-src 'none'; sandbox`; QR `download` gets CD; base |
| 41 | Avatar user/team photos | `avatars/photo.rs:794-800` | `image/png/jpeg/webp` | `private, no-store` | **own** nosniff; base; no CSP/CD |
| 42 | Notification tracking SVG | `notifications.rs:699-702`, `784-798` | `image/svg+xml` | `no-store` | base (nosniff/HSTS); **no CSP**, no CD/XFO/referrer |
| 43 | OAuth2 start 301 | `account/oauth2/start.rs:178-180`, `account/oauth2.rs:228-234` | — | `no-store, no-cache...`; `Pragma` | `Location`, nonce cookie; base; no referrer |
| 44 | OAuth2 callback 301 | `account/oauth2/complete.rs:338-345` | — | no-store (oauth helper) | `Location`, session cookies; base; no referrer |
| 45 | Mock / OAuth2 mock fixtures | `mock.rs:80-96`, `oauth2_mock.rs:90-118` | `text/html`, `image/png`, JSON | mostly — | main path (base); dev-only gates vary; no CSP on test HTML |
| 46 | Health / locale / catalogue JSON | `health.rs`, `locale.rs`, `console.rs:68-78` | JSON | — | base |

### 2.1 Cookie inventory

Only four cookie names are emitted by the Worker (`grep -n 'Set-Cookie'` under `crates/fullboard/worker/src`):

| Cookie | Set at | Attributes | Gaps |
|---|---|---|---|
| `a_session_<project>` | `session.rs:229-231` | `Path=/`, `Expires`, `HttpOnly`, `Secure` only when the observed scheme is HTTPS, `SameSite=None`, `Domain=.<host>` unless localhost/IP (`session.rs:237-244`) | No `Max-Age`, no `__Host-`; `SameSite=None` without `Secure` is rejected by modern browsers; subdomain-wide |
| `a_session_<project>_legacy` | `session.rs:228-230` | Same as above minus `SameSite` | Duplicate credential; browser default Lax; no `__Host-` |
| `a_oauth2_<project>` | `account/oauth2/start.rs:276-279` | `Path=/`, `Expires`, `HttpOnly`, `SameSite=Lax`, `Secure` only on HTTPS; host-only | No `Max-Age`; Secure scheme-dependent |
| `a_jwt_console` | `static_sites/preview.rs:103-106` | `Path=/`, `Expires` + 1 day, `HttpOnly`, `Secure` only on HTTPS; host-only | No `SameSite`; no `__Host-`; no `Max-Age` |

`X-Fallback-Cookies` (`session.rs:191-205`) returns the same session credential in a response header for SDKs without cookie support; it is deliberately exposed through CORS (`cors.rs:77`) and must be treated as a credential in any cache or logging policy.

### 2.2 Per-header coverage

| Header | Covered paths | Absent / weak paths |
|---|---|---|
| `Content-Security-Policy` | Storage view/download, S3 object, avatar favicon SVG | Notification SVG; static 404/errors; video manifests/captions; everything else is JSON/media (not required) |
| `X-Content-Type-Options` | All main-dispatch paths and static/avatar/storage/S3 asset handlers | Static 404/405/OPTIONS/redirects/errors, proxy redirects, function domains, force-HTTPS 426, MQTT, realtime 101 |
| `Referrer-Policy` | Static preview/private-site responses only | Console redirects, OAuth redirects, signed file responses, API |
| `Permissions-Policy` | None | All |
| `Strict-Transport-Security` | Main path and every main-dispatch HTTPS response | Custom domains, static sites, proxy redirects, function domains, MQTT/WS handshakes, preflight |
| `Cache-Control` | Errors, storage files/tokens, avatars, console alerts, static assets, video, deployment downloads, OAuth | Authenticated JSON successes, S3 XML, console redirects, force-HTTPS 302 |
| `Content-Disposition` | Storage view/download/push, S3 object, avatar QR download, deployment download | Static assets, video, avatars/photos (inline by design) |
| `X-Frame-Options` / `frame-ancestors` | Console redirects and `/versions` (`X-Frame-Options: SAMEORIGIN`) | Inline storage/S3 documents, notification SVG, static 404; no `frame-ancestors` anywhere |
| COOP / COEP / CORP | None | All; CORP on avatars would break embedding, so selective only |

---

## 3. Findings

### 1. Medium (conditional High) — the main API serves HTTP and does not enforce HTTPS

**Files:** `crates/fullboard/worker/src/lib.rs:73-118`, `crates/fullboard/worker/src/cors.rs:91-95`, `crates/fullboard/worker/src/compute_runtime.rs:129-150`, `crates/fullboard/worker/src/session.rs:215-216`
**Reference:** `app/controllers/general.php:1180-1189` redirects GET and rejects non-GET when `_APP_OPTIONS_FORCE_HTTPS=enabled`.
**Endpoints:** every `/v1/*` route when the visitor uses `http://` and the edge does not force HTTPS.

The Worker has no scheme check in `fetch()`. `compute_runtime::force_https()` is only called for custom-domain sites/functions (`static_sites.rs:33`, `compute_runtime.rs:106`). The main router never consults `_APP_OPTIONS_FORCE_HTTPS`; the variable only affects generated URLs (e.g. `origin.rs:249`, `oauth2.rs:221`) and is exposed to the console (`console.rs:232`). HSTS is emitted only when the request already arrived over HTTPS (`cors.rs:93`), so it cannot protect the first plaintext request.

**Impact:** If Cloudflare's "Always Use HTTPS" (or an equivalent edge rule) is not enabled, a first visit over HTTP receives a full API response. Session cookies are issued without `Secure` because `session.rs:215-216` tests the observed URL scheme; the legacy cookie (or a browser that accepts the primary) is then sent in cleartext, so an on-path attacker can read the credential. The shipped `.env` has `_APP_OPTIONS_FORCE_HTTPS=disabled` and `_APP_OPTIONS_ROUTER_FORCE_HTTPS=disabled` (`.env:35-36`), so a local/direct deployment using those defaults is exposed. **Deployment-dependent.**

**Fix:** Enforce HTTPS before routing: 301/308 (or 302, as the reference's redirect) for `GET`/`HEAD`, 426 for other methods, except explicitly configured loopback hosts. Keep HSTS on every HTTPS response and add a startup check that production refuses `_APP_OPTIONS_FORCE_HTTPS=disabled`.

---

### 2. Medium — custom-domain sites, functions and protocol upgrades bypass the global security-header hook

**Files:** `crates/fullboard/worker/src/lib.rs:76-80,81-83,87-89`; `crates/fullboard/worker/src/static_sites.rs:32-52,219-240`; `crates/fullboard/worker/src/static_sites/delivery.rs:79-84`; `crates/fullboard/worker/src/compute_runtime.rs:99-127,181-198`
**Endpoints:** any host routed by `project::proxy::route_host`; static-site 404/405/OPTIONS/directory redirects; function custom domains.

`fetch()` returns `route_host()` and MQTT/WebSocket responses **before** the `cors.apply()` call at `lib.rs:101`. Static asset delivery adds `nosniff` itself (`static_sites/delivery.rs:80`), but the 404 page (`static_sites.rs:219-227`), 405/OPTIONS (`static_sites.rs:100-111`), directory redirect (`static_sites.rs:229-234`) and platform error JSON (`static_sites.rs:63-67,87-89`) do not. Function custom domains return the guest's response with only `CDN-Cache-Control: no-store` added (`compute_runtime.rs:197`); the guest controls every other header.

**Impact:** A static site host that serves only custom-domain content never receives HSTS, so the first HTTP visit can be stripped and subsequent requests stay plaintext until an HTTPS request is made. Platform-generated 404 HTML is served without `nosniff` or CSP. Function responses can omit `nosniff`/HSTS entirely, and a guest can weaken headers on a platform host. **Deployment-dependent** on whether the edge adds HSTS at the zone.

**Fix:** Apply a `web` baseline after `route_host()` returns and after `Deployment::fetch()`: `Server`, `X-Content-Type-Options: nosniff`, HSTS when the request is HTTPS, and a restrictive CSP on platform-generated HTML. Add the same headers to every `static_sites` branch (404/405/OPTIONS/redirect/error). Do not let guest function/site code remove platform headers; merge guest headers over the baseline with a protected list.

---

### 3. Medium — session cookies are scoped to `Domain=.<host>`, always `SameSite=None`, and the legacy cookie has no `SameSite`

**Files:** `crates/fullboard/worker/src/session.rs:215-231,237-244`; `crates/fullboard/worker/src/static_sites/preview.rs:103-106`; `crates/fullboard/worker/src/account/oauth2/start.rs:276-279`
**Endpoints:** every session creation/refresh, account deletion, device switch, OAuth callback and preview authorization.

```rust
let secure = request.url()?.scheme() == "https";
let transport = if secure { "; Secure" } else { "" };
let domain = cookie_domain(request);           // "; Domain=.<host>" for non-localhost
let attributes = format!("; Path=/{domain}; Expires={expiry}{max_age}; HttpOnly{transport}");
headers.append("Set-Cookie", &format!("{name}_legacy={value}{attributes}"))?;
headers.append("Set-Cookie", &format!("{name}={value}{attributes}; SameSite=None"))
```

This matches the reference convention (`app/controllers/general.php:87` sets `cookieSamesite` to `None`; `Base.php:277-280` sets `Domain` and the legacy cookie), but the convention is broader than the modern baseline. The preview cookie (`static_sites/preview.rs:103-106`) omits `SameSite` entirely; the OAuth nonce cookie uses `Lax` and is the safest of the four.

**Impact:**
- On `http://`, the primary cookie carries `SameSite=None` without `Secure`; Chrome/Firefox reject that combination. The legacy cookie (no `SameSite`, no `Secure` on HTTP) is still accepted by the client and read as the fallback (`session.rs:250-264`), so the weaker duplicate becomes the effective session credential over plaintext.
- `Domain=.api.example.com` is sent to every subdomain of the API host. If a static site, function domain or custom domain is provisioned beneath that name, the browser sends the session cookie to that host. Function/site code does not receive it (cookies are stripped in `compute_runtime.rs:302-317`), but any future handler that forwards cookies, or any subdomain that is not stripped, is exposed. The absence of a `__Host-` prefix also lets a sibling subdomain overwrite the cookie for the parent domain.
- `SameSite=None` is broader than necessary for same-site console/API deployments; it increases CSRF surface for browsers that do not enforce the origin check.

**Fix:** Issue host-only cookies (drop `Domain`) or scope to the narrowest parent that actually needs sharing; use the `__Host-` prefix for host-only cookies. Always set `Secure` in production, independent of the observed scheme. Give the legacy cookie an explicit `SameSite=Lax` (or stop emitting it outside a compatibility window). Add `SameSite` to `a_jwt_console`. Consider `SameSite=Lax` for same-site apps and reserve `None` for documented cross-site SDK flows.

---

### 4. Medium (conditional) — authenticated JSON and S3 XML responses have no default private/no-store policy

**Files:** `crates/fullboard/worker/src/http.rs:42-46`; `crates/fullboard/worker/src/graphql.rs:120-133`; `crates/fullboard/worker/src/s3.rs:1772-1789`; `crates/fullboard/worker/src/cors.rs:85-89`
**Endpoints:** `GET /v1/account`, `GET /v1/teams`, storage/database metadata reads, `GET /v1/graphql`, S3 `ListBuckets`/`ListObjects`, console JSON, and any handler that does not explicitly set `Cache-Control`.

`json_response()` sets only `Content-Type`; `Cors::apply()` sets only `Vary: Origin`. Only a minority of handlers set `Cache-Control: private, no-store` (sessions, tokens, project, alerts). S3 XML responses (`s3.rs:1772-1789`) have no cache directive at all. `Vary` never includes `Cookie`, `Authorization`, `X-Appwrite-Project`, `X-Appwrite-Key` or `X-Appwrite-Session`.

**Impact:** A CDN cache rule, reverse proxy or shared cache configured on `/v1/*` or `/v1/s3/*` can store a response keyed only by URL and `Origin`, then serve one tenant's personal data, object listing or GraphQL result to another caller. Cloudflare does not cache dynamic JSON by default, so this is **deployment-dependent**, but the response headers give a cache no reason not to cache. The 45-day cache on storage *push* responses (`storage/files.rs:301`) and S3 user-supplied `Cache-Control` (`s3.rs:999-1028`) make the boundary harder to reason about.

**Fix:** Default every authenticated response to `Cache-Control: private, no-store` (or `private, max-age=0, must-revalidate`) unless a handler explicitly marks it public. Add `Vary: Origin, Cookie, Authorization, X-Appwrite-Project, X-Appwrite-Key` on API routes. Set `Cache-Control: no-store` on S3 XML success/error unless the caller supplied an explicit public policy. Document the CDN rule that `/v1/*` must bypass cache.

---

### 5. Medium — credential-bearing redirects and signed file responses have no `Referrer-Policy`

**Files:** `crates/fullboard/worker/src/console/redirects.rs:73-75`; `crates/fullboard/worker/src/account/oauth2.rs:228-234`; `crates/fullboard/worker/src/account/oauth2/complete.rs:338-345`; `crates/fullboard/worker/src/storage/files/delivery.rs:195-204`; `crates/fullboard/worker/src/s3.rs:980-996`
**Endpoints:** `GET /recover?userId=&secret=`, `GET /invite?...`, `GET /v1/account/sessions/oauth2/callback/...`, `GET /v1/storage/buckets/:bucket/files/:file/view?token=...`, S3 presigned `GET`.

Console redirects copy every query parameter, including recovery/invite secrets, into `Location` (`console/redirects.rs:63-71`), then return a 302 with no `Cache-Control` and no `Referrer-Policy`. OAuth start carries `state` in `Location`; the token-flow callback carries `secret`/`userId` in the success URL; neither redirect sets a referrer policy (`oauth2.rs:228-234`; `complete.rs:338-345`). Storage/S3 file responses can be requested with a `token`/`X-Amz-Signature` query and contain clickable links (PDF, text) but set no referrer policy.

**Impact:** Modern browsers default to `strict-origin-when-cross-origin`, which limits cross-origin leakage to the origin, but same-origin resources receive the full URL (including the secret), and older agents / explicit `no-referrer-when-downgrade` policies can leak it cross-origin. Recovery and invite secrets are single-use credentials; a referrer leak into analytics, logs or a third-party link can burn or expose them. **Low-to-Medium**, depending on what the console/site loads.

**Fix:** Add `Referrer-Policy: no-referrer` to every redirect that carries a credential and to signed file responses. Add `Cache-Control: no-store` to console redirects. Keep the existing `private_cache_headers()` behavior for static previews (`static_sites/preview.rs:136-142`) as the model.

---

### 6. Medium — MQTT WebSocket accepts any `Origin`

**Files:** `crates/fullboard/worker/src/mqtt.rs:80-118`; `crates/fullboard/worker/src/mqtt/tcp/websocket.rs:33-54`; compare `crates/fullboard/worker/src/realtime.rs:378,1197-1228`
**Endpoints:** `GET /v1/mqtt`, `GET /mqtt`, and `GET /` with `Sec-WebSocket-Protocol: mqtt`.

`mqtt::forward()` validates only the HTTP method, `Upgrade` and the `mqtt` subprotocol. The Durable Object does the same (`mqtt.rs:99-106`) and the tungstenite handshake helper only selects the subprotocol (`mqtt/tcp/websocket.rs:33-54`). Realtime performs a full origin allow-list check in `connect_socket()` (`realtime.rs:378`) via `rejected_origin()` (`realtime.rs:1197-1228`).

**Impact:** Any web page can open a cross-site MQTT WebSocket to the deployment. Authentication is explicit in the MQTT CONNECT packet (`appwrite-session` or `appwrite-jwt`, `mqtt/auth.rs:28-55`), so a browser does not attach ambient cookies and an attacker cannot read a victim's session without already possessing the token. The missing check still removes the browser origin boundary, enables token probing and cross-site connection floods, and lets an allowed origin's page drive MQTT on behalf of a token it can read. **Medium/Low.**

**Fix:** Reuse the realtime origin evaluation before the upgrade (project hosts, proxy hosts, console hosts for admin) and reject with a WebSocket close frame. At minimum require an `Origin` for browser-style handshakes and document that non-browser clients must omit it.

---

### 7. Medium — CORS preflight reflects any well-formed origin with credentials

**Files:** `crates/fullboard/worker/src/cors.rs:64-71,73-79`
**Reference:** `src/Appwrite/Network/Cors.php:41-44` throws when `allowedHosts === ['*']` and `allowCredentials === true`; `Cors::headers()` validates the host before reflecting.
**Endpoints:** every `OPTIONS` request.

```rust
pub(crate) fn preflight(request: &Request) -> Result<Response> {
    let origin = Origin::parse(&request.headers().get("origin")?.unwrap_or_default());
    let cors = Self { reflect: origin.can_reflect(&[], true).then(|| origin.header_value()), denial: None };
    ...
}
```

`can_reflect(&[], true)` skips the allow-list (`origin.rs:38-40`: `preflight || matches_host(...)`), and `apply()` unconditionally sends `Access-Control-Allow-Credentials: true` (`cors.rs:78`). The actual request still goes through `Cors::inspect()` and returns 403 for a disallowed origin (`cors.rs:56-61`; `lib.rs:92-94`), so this is not a direct data-read bypass. A second origin-independent branch exempts every `POST` to an OAuth callback path (`cors.rs:57-60`); nonce binding in `oauth2/complete.rs:129-134` mitigates login CSRF, but the exemption should be tested and documented.

**Impact:** An unregistered origin receives a successful credentialed preflight, then a 403 on the real request. This violates the reference's credential invariant, enables origin-policy probing and preflight cache pollution, and can mislead clients into believing an origin is allowed. A reverse proxy that caches preflights per `Vary: Origin` is safe; one that ignores `Vary` is not. **Low/Medium.**

**Fix:** Resolve the project and host allow-list in `preflight()` exactly as `inspect()` does, or call `inspect()` with a synthetic `OPTIONS` origin and reflect only when `allowed`. Emit `Access-Control-Allow-Credentials` only when `reflect.is_some()`. Keep `Vary: Origin`.

---

### 8. Medium — inline storage/S3 documents are frameable and CSP lacks `sandbox`/`frame-ancestors`

**Files:** `crates/fullboard/worker/src/storage/files/delivery.rs:196-204`; `crates/fullboard/worker/src/s3.rs:988-995`
**Endpoints:** `GET /v1/storage/buckets/:bucket/files/:file/view`, S3 `GET` object with an inline MIME type.

Both handlers set `Content-Security-Policy: script-src 'none';` for views (downloads use `sandbox; script-src 'none';`). Neither sets `X-Frame-Options` or `frame-ancestors`. The inline MIME list includes `application/pdf`, Office documents, audio/video and images (`app/config/storage/mimes.php`); PDF is active content with its own scripting model, and Office/PDF viewers can be framed. SVG is forced to `attachment` (`delivery.rs:182`; S3 `requires_attachment()` `s3.rs:1031-1042`), which is correct.

**Impact:** Clickjacking of a file view on the API origin: an attacker can frame a victim's signed file URL and overlay UI. PDF JavaScript is not governed by CSP `script-src`, so a malicious PDF still runs its own actions inside the viewer. The absence of `frame-ancestors` also means a future HTML-like inline type would be frameable by default. **Low/Medium.**

**Fix:** Add `X-Frame-Options: DENY` (or `Content-Security-Policy: frame-ancestors 'none'`) to view responses. Add `sandbox` to the CSP for all inline views, not only downloads. Force attachment for PDF/Office if the product does not need inline viewing, or serve files from a separated user-content origin.

---

### 9. Low/Medium — notification tracking SVG is served inline with no CSP

**Files:** `crates/fullboard/worker/src/notifications.rs:699-702,784-798`
**Endpoint:** `GET /v1/notifications/...` tracking/logo route.

`render_logo()` returns an SVG containing a `<style>` element, and the handler responds with `Content-Type: image/svg+xml` and `Cache-Control: no-store` only. The main-path `cors.apply()` adds `nosniff` and HSTS, but there is no CSP, no `Content-Disposition`, and no `X-Frame-Options`. The markup is static and `theme` is constrained to `system/light/dark`, so there is no injection today.

**Impact:** This is the only inline SVG surface without the sandbox CSP already applied to avatars (`avatars/generated.rs:481-489`) and storage/S3 SVG. Any future template interpolation, localization change or refactor that makes the SVG body user-influenced becomes script execution on the API origin. A defense-in-depth regression, not a current exploit. **Low/Medium.**

**Fix:** Add `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; sandbox` (or replace the `<style>` block with explicit `fill` attributes and use `default-src 'none'; sandbox`). Optionally add `Content-Disposition: inline` and `X-Frame-Options: DENY`. Keep `nosniff`.

---

### 10. Low/Medium — static 404/405/redirect/error responses lack nosniff and CSP

**Files:** `crates/fullboard/worker/src/static_sites.rs:100-111,219-240`; `crates/fullboard/worker/src/static_sites/delivery.rs:87-89`
**Endpoints:** static-site 404 HTML, 405/OPTIONS, directory 308, unavailable 503, and platform errors on custom domains.

The 404 page is a platform-generated HTML document (`app/views/general/404.phtml`) with inline CSS. It sets `Content-Type: text/html; charset=utf-8`, `Content-Length` and public cache headers, but no `X-Content-Type-Options`, CSP or `X-Frame-Options`. 405/OPTIONS/redirect responses have no body and no baseline. `unavailable()` delegates to `http::error` JSON on an early path, so it also lacks `nosniff`/HSTS.

**Impact:** Platform-generated HTML on custom domains has no MIME-sniffing or framing defense. The page is constant and has no script today, so this is hardening, but an attacker who can frame the 404 page can overlay UI on the site origin. `Cache-Control: public` on errors can persist them in intermediaries longer than intended. **Low.**

**Fix:** Add `X-Content-Type-Options: nosniff` and `Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'` to the 404 page. Use `Cache-Control: no-store` for 4xx/5xx. Add HSTS on HTTPS custom hosts. Apply the same baseline to the 405/OPTIONS/redirect branches.

---

### 11. Low — console redirects omit `Cache-Control` and `Referrer-Policy`; obsolete `X-XSS-Protection` includes the request URI

**Files:** `crates/fullboard/worker/src/console/redirects.rs:73-75`; `crates/fullboard/worker/src/console.rs:98-108`
**Endpoints:** `/`, `/login`, `/register`, `/recover`, `/invite`, `/auth/*`, `/register/*`.

`web_headers()` adds `X-Frame-Options: SAMEORIGIN`, `X-XSS-Protection: 1; mode=block; report=/v1/xss?url=<encoded URI>` and `X-UA-Compatible: IE=Edge`. The 302 has no `Cache-Control` and no `Referrer-Policy`. The XSS report URL includes the full request URI (percent-encoded, so no header injection).

**Impact:** Recovery/invite secrets in the redirect query are not protected by `no-store` or `no-referrer`. `X-XSS-Protection` is removed from modern browsers and has a history of introducing side channels in old ones; the report URL is dead weight and adds request data to a header. **Low.**

**Fix:** Add `Cache-Control: no-store` and `Referrer-Policy: no-referrer` to console redirects. Replace `X-XSS-Protection` with `0` or remove it. Keep `X-Frame-Options` for any actual HTML page; it is harmless on a redirect.

---

### 12. Low — HSTS is short, lacks `includeSubDomains`/`preload`, and is skipped on preflight/early paths

**Files:** `crates/fullboard/worker/src/cors.rs:91-95`; `crates/fullboard/worker/src/lib.rs:76-89`
**Endpoints:** all HTTPS responses on the main path; none on early paths.

`max-age=10886400` is 126 days, matching the reference. It has no `includeSubDomains` and no `preload`, and it is only added when `!preflight` and the request URL scheme is HTTPS. Static sites, function domains, proxy redirects, MQTT and WebSocket handshakes never add it.

**Impact:** Protection expires after 126 days, subdomains are not covered, and hosts that only serve custom-domain content never learn HSTS. A first visit over HTTP remains strippable (see finding 1). **Low/Medium, deployment-dependent.**

**Fix:** Move to `max-age=31536000; includeSubDomains` after confirming every subdomain supports HTTPS, then consider `preload`. Apply it from a shared baseline to every HTTPS response, including static/function/proxy and preflight if desired. Do not send HSTS over HTTP.

---

### 13. Low — CORS allows client-supplied forwarding headers; avatar throttling falls back to `X-Forwarded-For`

**Files:** `crates/fullboard/worker/src/cors.rs:16-17`; `crates/fullboard/worker/src/avatars/generated.rs:180-189`
**Endpoints:** all CORS endpoints; `/v1/avatars/image`, `/v1/avatars/favicon`, `/v1/avatars/screenshot`.

`ALLOWED_HEADERS` includes `X-Forwarded-For` and `X-Forwarded-User-Agent`. The avatar throttle prefers `CF-Connecting-IP`, but falls back to the first `X-Forwarded-For` value when the Cloudflare header is absent, and the fallback is keyed only by route + address.

**Impact:** An allowed web origin can set `X-Forwarded-For` on a CORS request. When `CF-Connecting-IP` is present (normal Cloudflare traffic) the spoof is ignored; when it is absent (direct Worker/dev/alternate proxy), a caller can rotate the header and bypass the per-IP avatar quota. The header has no legitimate browser use. **Low**, abuse/availability.

**Fix:** Remove `X-Forwarded-For` and `X-Forwarded-User-Agent` from the CORS request allow-list. Trust only `CF-Connecting-IP` from the edge; if a non-Cloudflare proxy is supported, validate a shared secret or configured proxy list. Add per-project/user quotas in addition to per-IP.

---

### 14. Low — no baseline `Referrer-Policy`/`Permissions-Policy`, and no COOP/COEP/CORP

**Files:** `crates/fullboard/worker/src/cors.rs:73-97` (baseline only)
**Endpoints:** all API/console responses; platform HTML on static 404/mock.

The Worker never sends `Referrer-Policy`, `Permissions-Policy`, `Cross-Origin-Opener-Policy`, `Cross-Origin-Embedder-Policy` or `Cross-Origin-Resource-Policy`. The PHP reference does not either, so this is a modern-baseline gap rather than a port regression. Most responses are JSON or media, where these headers have little effect. The HTML surfaces are the static 404 page, mock fixtures, notification SVG and user static sites.

**Impact:** No referrer hardening on API/console responses (see finding 5), no permissions policy on platform HTML, no cross-origin isolation. A blanket `CORP: same-origin` would break avatars, storage files and user sites, so it must be selective. **Low / hardening.**

**Fix:** Add `Referrer-Policy: strict-origin-when-cross-origin` (or `no-referrer` for credential surfaces) globally; add `Permissions-Policy` to platform HTML documents; add COOP to any console HTML served by the Worker; add CORP only to non-embeddable platform resources. Document the intentional exceptions for avatars, storage and static sites.

---

### 15. Low — S3 XML error bodies echo the full request query (including `X-Amz-Signature`) and have no cache directive

**Files:** `crates/fullboard/worker/src/s3.rs:1782-1789`; `crates/fullboard/worker/src/s3/xml.rs:24-29`
**Endpoints:** every S3 error, including 403/404/416 and SigV4 failures.

`error_response()` builds `Resource` as `path?query` (`s3.rs:1783`) and passes it to `xml::error()`. `xml::escape()` correctly escapes XML metacharacters (`s3/xml.rs:250-263`), so this is not XSS. But the query can contain `X-Amz-Credential`, `X-Amz-Signature`, `X-Amz-Security-Token`, `response-content-disposition` and object names. The response has no `Cache-Control`.

**Impact:** Signed-URL material and object keys are reflected into error bodies and any upstream log that records response bodies. A shared cache that stores S3 errors can retain them. The signature is time-limited, but it is still a bearer credential until expiry. **Low.**

**Fix:** Build `Resource` from the path only, or redact `X-Amz-*`, `Signature`, `token` and `key` parameters before echoing. Add `Cache-Control: no-store` to S3 XML responses (success and error). Keep XML escaping.

---

---

## 4. Deployment checklist

Use this list when promoting a deployment; each item is deployment-dependent and cannot be proven from the Worker source alone.

1. Enable Cloudflare **Always Use HTTPS** for every Worker hostname and every custom hostname; confirm `http://` returns 301/308 and never reaches `fetch()` with a session cookie.
2. Confirm the edge/zone adds HSTS with `includeSubDomains` to custom site/function hosts, or deploy finding 2's baseline.
3. Ensure no CDN cache rule matches `/v1/*` or `/v1/s3/*`; if one does, verify it honors `Cache-Control` and `Vary` (finding 4).
4. Keep user content (static sites, function domains) on a registrable domain separate from the API/console cookie domain, or remove `Domain` from session cookies (finding 3).
5. Verify the console URL and site preview domains are HTTPS and not parent/child of the API cookie domain.
6. Add a synthetic check that every response path in §2 carries `X-Content-Type-Options: nosniff`, and that `/`, `/recover`, OAuth callbacks and file views carry `Referrer-Policy: no-referrer`.
7. Do not assume MQTT is protected by a browser origin policy; the Worker does not enforce one. Require a token-bound connection and monitor connection floods (finding 6).
8. If `_APP_OPTIONS_FORCE_HTTPS=disabled` in any non-local environment, treat it as a release blocker; the Worker does not compensate (finding 1).

---

## 5. Top 15 issues

| # | Severity | Issue | Primary location |
|---|---|---|---|
| 1 | Medium (conditional High) | Main API serves HTTP; no Worker-level HTTPS redirect; HSTS only after a successful HTTPS request | `lib.rs:73-118`, `cors.rs:91-95` |
| 2 | Medium | Custom-domain sites/functions, proxy redirects and WS/MQTT handshakes bypass the global header hook; static 404/405/redirect/error lack baseline | `lib.rs:76-89`, `static_sites.rs:100-240`, `compute_runtime.rs:181-198` |
| 3 | Medium | Cookies use `Domain=.<host>`, always `SameSite=None`, legacy cookie has no `SameSite`, `Secure` depends on observed scheme | `session.rs:215-244`, `static_sites/preview.rs:103-106` |
| 4 | Medium (conditional) | Authenticated JSON/S3 XML responses have no private/no-store default and no `Vary` on credential headers | `http.rs:42-46`, `graphql.rs:120-133`, `s3.rs:1772-1789` |
| 5 | Medium | Credential-bearing redirects and signed file responses have no `Referrer-Policy`; console 302 has no `Cache-Control` | `console/redirects.rs:73-75`, `oauth2.rs:228-234`, `storage/files/delivery.rs:195-204`, `s3.rs:980-996` |
| 6 | Medium | MQTT WebSocket has no Origin validation, unlike realtime | `mqtt.rs:80-118`, `mqtt/tcp/websocket.rs:33-54` |
| 7 | Medium | CORS preflight reflects any well-formed origin with `Allow-Credentials: true` | `cors.rs:64-79` |
| 8 | Medium | Inline storage/S3 documents are frameable; CSP lacks `sandbox`/`frame-ancestors` | `storage/files/delivery.rs:196-204`, `s3.rs:988-995` |
| 9 | Low/Medium | Notification tracking SVG is inline with no CSP | `notifications.rs:699-702` |
| 10 | Low/Medium | Static 404/405/OPTIONS/redirect/error lack nosniff/CSP and use public cache headers | `static_sites.rs:100-240` |
| 11 | Low | Console redirects omit cache/referrer policy; obsolete `X-XSS-Protection` reflects the URI | `console/redirects.rs:73-75`, `console.rs:98-108` |
| 12 | Low | HSTS is 126 days without `includeSubDomains`/`preload`, and is skipped on early paths | `cors.rs:91-95`, `lib.rs:76-89` |
| 13 | Low | CORS allows `X-Forwarded-For`; avatar throttle falls back to it | `cors.rs:16-17`, `avatars/generated.rs:180-189` |
| 14 | Low | No global `Referrer-Policy`/`Permissions-Policy`; no COOP/COEP/CORP | `cors.rs:73-97` |
| 15 | Low | S3 XML errors echo the full query (including signatures) and have no no-store | `s3.rs:1782-1789`, `s3/xml.rs:24-29` |

---

## 6. No issue found

The following were checked and are **not** reported as vulnerabilities. Several are explicitly stronger than the reference and should be kept as regression tests.

- **Storage/S3 SVG handling.** Storage uploads sanitize SVG and refuse multi-part SVG (`storage/files/upload.rs:158-168`); storage delivery forces `Content-Disposition: attachment` for SVG (`delivery.rs:182`); S3 forces attachment for SVG and every non-inline MIME, checking both the stored and overridden type (`s3.rs:1031-1042`). The inline SVG risk is closed.
- **Avatar favicon SVG CSP.** `avatars/generated.rs:481-489` sends `Content-Security-Policy: default-src 'none'; sandbox` after sanitization. The older `docs/security-review.md` finding 16 cites lines that have since moved; the current code has the fix.
- **MIME sniffing on the main surface.** Every main-dispatch response gets `X-Content-Type-Options: nosniff` from `cors.rs:92`; storage (`delivery.rs:200`), S3 (`s3.rs:990`), static assets (`static_sites/delivery.rs:80`) and avatars (`avatars/generated.rs:1094`) also set it directly. The gaps are confined to early paths listed in finding 2.
- **Error responses cannot be cached.** `http::error()` sets `Cache-Control: no-cache, no-store, must-revalidate`, `Expires: 0`, `Pragma: no-cache` (`http.rs:67-70`). This covers API errors, avatar errors and storage range errors on the main path. S3 XML errors are the exception handled in finding 15.
- **JSON and XML escaping.** `http::json_response()` serializes with `serde_json`; S3 XML escapes `& < > "` (`s3/xml.rs:250-263`); console email templates escape translation values except the four intentionally rich fields (`console/templates.rs:92-106,139-153`). No reflected HTML/XML injection was found in error bodies.
- **`Content-Disposition` construction is injection-safe.** Storage sanitizes quotes, backslashes and control characters and percent-encodes the RFC 5987 filename (`delivery.rs:183-198`); S3 does the same (`s3.rs:1044-1057`). CR/LF cannot enter a Worker header value.
- **Redirect allow-lists.** OAuth start uses `registered_redirect()` with a host allow-list, rejects userinfo/control characters/backslashes (`http.rs:7-39`); proxy redirects reject whitespace/control/backslash and non-http(s) schemes (`proxy/mutation.rs:257-266`); console redirects validate the console URL scheme/host/userinfo/query/fragment (`console/redirects.rs:30-40`). No open redirect was found.
- **No wildcard ACAO on actual requests.** `Cors::apply()` deletes `Access-Control-Allow-Origin` when the origin is not allow-listed (`cors.rs:80-84`), and `Vary: Origin` is appended (`cors.rs:85-89`). The preflight exception is finding 7.
- **No `Access-Control-Allow-Credentials` with a literal `*`.** The header is always paired with a reflected concrete origin, never `*`, so it is not an invalid/browser-rejected combination.
- **HSTS is not sent over HTTP.** `cors.rs:93-95` checks the scheme; per RFC 6797 this is correct. The issue is the absence of an HTTP redirect (finding 1), not the conditional HSTS.
- **Session cookies are `HttpOnly` and percent-encoded.** All four cookie paths set `HttpOnly`; values use `NON_ALPHANUMERIC` percent encoding (`session.rs:226`) or a restricted character set (`static_sites/preview.rs:95-98`). No cookie-injection or header-splitting path was found.
- **OAuth nonce cookie is scoped and `SameSite=Lax`.** `account/oauth2/start.rs:276-279` sets `HttpOnly`, `SameSite=Lax`, `Secure` on HTTPS, host-only (no `Domain`). It is the strongest cookie in the set.
- **Session cookies are stripped from user code.** `compute_runtime::forwarded_request()` deletes `a_session_*` and `a_jwt_console` cookies and `x-fallback-cookies` before invoking functions/sites (`compute_runtime.rs:294-322`). This closes the most dangerous consequence of the broad cookie domain.
- **Static preview credential handling.** `/_appwrite/authorize` accepts a JWT in the query, validates its character set and project access, then redirects to a path without the token; it sets a host-only `HttpOnly` cookie and `Referrer-Policy: no-referrer`/no-store on the response (`static_sites/preview.rs:69-108,136-142`). The token is not carried into `Location`.
- **Static site caching does not poison.** Public assets use `public, max-age=0, must-revalidate` + `CDN-Cache-Control: no-store`; private previews override with no-store (`static_sites.rs:236-240`; `preview.rs:136-142`). 304/ETag handling is correct.
- **S3 `response-content-*` overrides cannot turn a stored non-inline object into active HTML.** `requires_attachment()` checks the stored type and the override type (`s3.rs:1031-1042`); `nosniff` and `script-src 'none'` are applied to object responses (`s3.rs:988-990`).
- **No `X-Powered-By` or server-version leak.** `Server: Appwrite` is constant (`cors.rs:90`); the API version appears only in JSON error bodies (`http.rs:56-65`), which is existing reference behavior.
- **CORS `Vary: Origin` is appended rather than overwritten.** Existing `Vary: Accept` from avatar negotiation is preserved (`cors.rs:85-89`; `avatars/generated.rs:850-853`; `storage/files/preview.rs:173-175`).
- **`X-Frame-Options` on console web responses.** `console.rs:106` sets `SAMEORIGIN`, matching `Console/Http/Init/Web.php:25`; the issue is only that other HTML surfaces do not have it.
- **`Permissions-Policy`/CORP on media.** Avatars, storage files and static sites are intentionally embeddable. A blanket `Cross-Origin-Resource-Policy: same-origin` would break `<img>`/video embedding, so its absence is not classified as a defect.
- **Reference parity for storage caching.** Storage view/download uses `private, no-store` (`delivery.rs:199`) while the reference uses `private, max-age=3888000` (`Storage/.../View/Get.php:178`). The Rust behavior is safer; the only caveat is the performance difference, not a security defect.
- **Deployment downloads are attachment-only.** `project/compute/downloads.rs:100-103` sets `Content-Type: application/gzip`/`application/octet-stream` and `Content-Disposition: attachment`. The 45-day private cache is a reference-parity hardening item, not a header omission.
