# Configuration catalogue coverage

The Worker embeds or generates data from the reference `app/config/**` tree and
from a few PHP classes. Some catalogues are generated at build time
(`crates/fullboard/worker/build.rs`, `build/*.rs`), one is committed under
`crates/fullboard/worker/data`, and several are hand-written mirrors in `src`
that no generator checks. This document records what each catalogue feeds, how
it is verified, and the gaps that remain.

The repeatable check is
[`crates/fullboard/migration/fixtures/config-coverage-proof.mjs`](../crates/fullboard/migration/fixtures/config-coverage-proof.mjs).
It reads the reference PHP files and the Worker artefacts (build outputs and
mirror tables) and exits non-zero when an entry is missing or differs.

## Running the proof

```sh
cargo +1.99.1 check -p fullboard-worker --offline
node crates/fullboard/migration/fixtures/config-coverage-proof.mjs
```

The proof discovers the newest `target/{debug,release}/build/fullboard-worker-*/out`
directory. Pass one explicitly when several profiles coexist:

```sh
node crates/fullboard/migration/fixtures/config-coverage-proof.mjs \
  target/debug/build/fullboard-worker-<hash>/out
```

`cargo check` is required because `compute-events.json`, the Console scope and
OAuth2 catalogues, the native OIDC profiles and `geo-translations.json` only
exist in the build output directory. The proof fails rather than silently
skipping when the outputs are missing.

## Mismatch matrix

| Catalogue entry | Reference value | Worker consumer | Impact | Status |
|---|---|---|---|---|
| `project.php` `rows.read` | Scope listed between `indexes.write` and `rows.write` (117 project scopes) | `crates/fullboard/worker/src/project/keys/scopes.rs:2` (`PROJECT_SCOPES`, 115 entries) | Project key create/update and key import reject a scope the Console offers; a key made in the Console with `rows.read` cannot be created through the API | Open |
| `project.php` `documents.read` | Scope listed between `attributes.write` and `documents.write`, marked `deprecated` but still published | same `PROJECT_SCOPES` | Same rejection for legacy keys and imports that carry the deprecated scope | Open |
| `storage/formats.php` `extensions.war` | `application/java-archive` | `crates/fullboard/worker/src/s3.rs:54` (`FORMATS`, 10 entries, `[(&str, &str); 10]`) | An S3 PUT of a `.war` whose sniffed type is ambiguous (`application/zip`) keeps the zip type instead of `application/java-archive` | Open |
| `locale/translations/*.json` `emails.invitation.*` | 8 strings in the English catalogue, translated per locale | `crates/fullboard/worker/build.rs` filter → `geo-translations.json` → `src/locale.rs` | The Console template preview for `invitation` fell back to English for every non-English locale | Fixed in `build.rs` |
| `locale/translations/*.json` `emails.sessionAlert.*` | 10 strings in the English catalogue, translated per locale | same | Same fallback for `sessionAlert` | Fixed in `build.rs` |
| OAuth2 provider parameter key order | Response model order `$id, name, example, hint` | `crates/fullboard/worker/build/console/oauth.rs` → `console-oauth2-providers.json` | Parameters declared as a PHP array serialize alphabetically (`$id, example, hint, name`) for providers such as Apple; JSON objects are unordered for clients, so this only matters to byte-for-byte response tests | Noted |

No other catalogue entry differed: events, project/organization Console scopes,
inline MIME types, preview inputs/logos, output formats, OAuth2 providers and
native OIDC profiles, avatar artwork, locale lists and mail templates, auth
methods, optional services, protocols, video codecs, alert types, platform
types and origin schemes all matched their reference files.

## Coverage matrix

| Catalogue | Reference | Worker consumer | Proof check |
|---|---|---|---|
| Events | `app/config/events.php` | `src/webhooks/catalogue.rs` (`SPECS`, event validator and webhook variants), `build/compute.rs` → `compute-events.json` | `events build output`, `events webhook catalogue` |
| Project scopes | `app/config/scopes/project.php` | `src/project/keys/scopes.rs` (`PROJECT_SCOPES` key validation), `build/console.rs` → `console-project-scopes.json` | `scopes project key validator`, `scopes project build output` |
| Organization scopes | `app/config/scopes/organization.php` | `build/console.rs` → `console-organization-scopes.json` | `scopes organization build output` |
| Inline MIME types | `app/config/storage/mimes.php` | `src/storage/files/delivery.rs`, `src/s3.rs` (line readers) | `storage inline mimes` |
| Preview inputs | `app/config/storage/inputs.php` | `src/storage/files/preview.rs` | `storage preview inputs` |
| Preview logos | `app/config/storage/logos.php` | `src/storage/files/preview.rs` | `storage preview logos` |
| Ambiguous formats | `app/config/storage/formats.php` | `src/s3.rs` (`FORMATS`, `AMBIGUOUS`) | `storage formats` |
| Output formats | `app/config/storage/outputs.php` | `src/storage/files/preview.rs` through `utopia_image::OutputFormat` | `storage outputs` |
| Negotiated outputs | `app/config/storage/outputs-auto.php` | `src/storage/files/preview.rs` | `storage negotiated outputs` |
| OAuth2 providers | `app/config/oAuthProviders.php`, `Project/Http/Project/OAuth2/Base.php`, provider actions | `src/project/providers.rs`, `build/console/oauth.rs` → `project-oauth2-providers.json`, `console-oauth2-providers.json`, `native-oidc-providers.json` | `oauth provider order`, `oauth project catalogue`, `oauth console catalogue`, `oauth native OIDC catalogue` |
| Avatar artwork | `app/config/avatars/{browsers,credit-cards,flags}.php` | `src/avatars/assets.rs` (embedded PNGs) | `avatars catalogues` |
| Locale lists | `app/config/locale/{codes,countries,continents,eu,currencies,languages,phones}.php` | `crates/fullboard/worker/data/locale.json` | `locale data` |
| Mail template ids | `app/config/locale/templates.php` | `src/console/templates.rs`, `src/project/templates.rs` | `locale templates` |
| Mail templates | `app/config/locale/templates/*.tpl` | `src/console/templates.rs` (`config()`) | `locale rendered placeholders` |
| Mail translations | `app/config/locale/translations/*.json` | `build.rs` → `geo-translations.json`, `src/locale.rs` | `locale mail translations` |
| Auth methods | `app/config/auth.php` | `src/project/model.rs` (`AUTH_METHODS`) | `auth methods` |
| Optional services | `app/config/services.php` | `src/project/model.rs` (`OPTIONAL_SERVICES`) | `optional services` |
| Protocols | `app/config/protocols.php` | `src/project/model.rs` (`PROTOCOLS`) | `protocols` |
| Video codecs | `app/config/videos-codecs.php` | `src/videos/model.rs` (`CODECS`) | `video codecs` |
| Alert types | `app/config/alerts.php` | `src/console/alerts.rs` (type-wide opt-out) | `alert opt-out` |
| Platform types and schemes | `src/Appwrite/Network/Platform.php` | `src/project/platforms.rs`, `src/origin.rs` | `platform types`, `origin schemes` |

`src/Appwrite/Network/Platform.php` is used because there is no
`app/config/platforms.php`; `app/config/platform.php` is environment-driven and
has no static list to embed.

## Fixed in this pass

### Mail translations for invitation and session-alert templates

`build.rs` builds `geo-translations.json` from
`app/config/locale/translations/*.json`, retaining only the namespaces the
Worker reads. It dropped `emails.invitation.*` and `emails.sessionAlert.*`,
although both template ids are published by `app/config/locale/templates.php`
and rendered by the Console template preview
(`src/console/templates.rs`). Non-English previews therefore fell back to
English for those two templates.

`build.rs` now keeps both namespaces. The proof reads every
`emails.<published template>.*` string and fails when a translation file
defines a key that the generated subset drops.

## Open mismatches

These are real differences in Worker modules owned outside this pass. The proof
keeps failing until they are fixed; the reference values are in the named
files.

### Project key scopes: `rows.read` and `documents.read` are rejected

- Reference: `app/config/scopes/project.php` lists 117 scopes, including
  `rows.read` and `documents.read`.
- Worker: `crates/fullboard/worker/src/project/keys/scopes.rs:2` lists 115.
  `rows.read` is absent between `indexes.write` (line 38) and `rows.write`
  (line 39); `documents.read` is absent between `attributes.write` (line 44)
  and `documents.write` (line 45).
- Impact: `POST/PUT /v1/project/keys`, key import, the compute resource `scopes`
  field and the ephemeral runtime key filter (`project/keys/ephemeral.rs`, which
  silently drops scopes absent from `PROJECT_SCOPES`) reject or discard a scope
  that the Console catalogue (`console-project-scopes.json`, generated from the
  same reference file) offers to clients. A key created in the Console with
  `rows.read` or `documents.read` cannot be created or re-imported through the
  API, and a function granted those scopes runs without them. `rows.read` is not
  deprecated in the reference.
- Fix: insert both entries in their reference position in `PROJECT_SCOPES`.

### S3 extension map: `war` is missing

- Reference: `app/config/storage/formats.php` `extensions` has 11 entries,
  including `'war' => 'application/java-archive'`.
- Worker: `crates/fullboard/worker/src/s3.rs:54` declares `FORMATS` with 10
  entries (the array type is `[(&str, &str); 10]`); `war` is absent while
  `xpi` is present.
- Impact: `POST /v1/s3` with an ambiguous sniffed type (for example
  `application/zip`) and a `.war` file name does not map to
  `application/java-archive`, so the uploaded object keeps the ambiguous type.
- Fix: add `("war", "application/java-archive")` and change the array length to
  `11`.

## Deliberately outside the proof

- **Avatars OS artwork** (`app/config/avatars/os.php`, 3 active codes) is not
  exposed by a reference HTTP route and is not embedded by the Worker. It is
  reported as `info` only.
- **Account and compute scopes** (`app/config/scopes/account.php` and
  `compute.php`) are not embedded in a Worker catalogue: the account token
  routes do not validate a scope list, and the compute namespace lists are
  empty. Reported as `info` only.
- **Audit labels** (`audits.event` in PHP, `audit_event` in D1) are not part of
  `events.php` and have no catalogue validator. Internal event names such as
  `webhooks.[id].update`, `oauth2.[id].update`, `templates.[id].update` and
  `sites.[id].logs.[id].delete` are emitted by both the reference and the
  Worker but are absent from `events.php`; they are intentionally not treated
  as catalogue misses.
- **GraphQL metadata**, runtimes, SDK versions and framework descriptors have
  their own generators and proofs. `build/graphql.rs` is excluded from this
  pass.
- **Response shapes and ordering**: the proof compares catalogue values, not
  every serialized response field order. For example, the generated Console
  OAuth2 provider parameters are correct but their JSON key order is
  alphabetical for parameters built from a PHP array, while the reference
  response model emits `$id, name, example, hint`. JSON objects are unordered
  for clients; a byte-for-byte response test would still need to normalize it.

## Last run

```
config coverage: 29 checks, 2 failed
  FAIL scopes project key validator  ... missing ["rows.read","documents.read"]
  FAIL storage formats               ... missing ["war"]
```

The 27 other checks pass or are informational, including the regenerated `geo-translations.json`,
which now contains the invitation and session-alert strings the Console
template preview renders (8 and 10 strings in the English catalogue).