# Console feature gaps closed and remaining

Snapshot: 2026-11-24, `HEAD b9e56f4e3e`. This is static source review only.
Bun is not installed and `apps/console/node_modules` is absent, so the Console
was not installed, built or served, and no browser test was run. A focused
TypeScript check used the pinned SDK tarball in a temporary directory; the
whole Console type-check, ESLint and the Vite build were not run. See
"Validation performed".

Scope: the Console screens for the capabilities the Rust Worker now serves,
based on [`console-ui-coverage.md`](console-ui-coverage.md) and
[`console-api-coverage.md`](console-api-coverage.md). Existing screens were
verified against the routes listed in [`api-mapping.md`](api-mapping.md).

## 1. Added: user security (passkeys and MFA recovery codes)

This closes gaps 3 and 4 in `console-ui-coverage.md` section 5.

**Entry point:** user row context menu on
`/projects/$projectId/auth/users` -> Security.

**URL:** `/projects/$projectId/auth/users/$userId?view=security`

The view lives on the existing user detail route instead of a new child route
because the tab list is rendered by
`components/pages/projects/$projectId/auth/users/View.tsx`, a file the
accessibility/i18n agents were modifying. A search parameter keeps the same
project/auth/user context and avoids hand-editing the generated
`routeTree.gen.ts`. When `View.tsx` is free, this can become a real tab; see
"Remaining gaps".

| Piece                                                  | File                                                                                         |
| ------------------------------------------------------ | -------------------------------------------------------------------------------------------- |
| Screen and cards                                       | `apps/console/src/components/pages/projects/$projectId/auth/users/Security.tsx` (new)        |
| Query and mutation hooks                               | `apps/console/src/lib/react-query/hooks/user-security.ts` (new)                              |
| Hook barrel export                                     | `apps/console/src/lib/react-query/hooks/index.ts` (one export line)                          |
| User detail route (`?view=security`, prefetch, branch) | `apps/console/src/routes/_public/projects.$projectId.auth.users.$userId.tsx`                 |
| Context-menu entry                                     | `apps/console/src/components/pages/projects/$projectId/auth/_components/UserContextMenu.tsx` |

### API calls

Passkeys:

- `GET /v1/users/:userId/passkeys` (`users.listPasskeys`)
- `PATCH /v1/users/:userId/passkeys/:passkeyId` (`users.updatePasskey`)
- `DELETE /v1/users/:userId/passkeys/:passkeyId` (`users.deletePasskey`)

Recovery codes:

- `GET /v1/users/:userId/mfa/recovery-codes` (`users.getMFARecoveryCodes`)
- `PATCH /v1/users/:userId/mfa/recovery-codes` (`users.createMFARecoveryCodes`,
  creates the first set; the Worker answers `409` when codes already exist)
- `PUT /v1/users/:userId/mfa/recovery-codes` (`users.updateMFARecoveryCodes`,
  rotates and invalidates every old code)

### Capabilities

- Passkeys: list names, creation dates and last-used dates; rename inline;
  revoke with a confirmation dialog. The list is not paginated because the
  Worker caps passkeys per user and the default first page holds the full set.
- Passkeys: the admin API has no create route. Registration is the account
  self-service ceremony (`/v1/account/passkeys`), so the screen shows a
  disabled "Add passkey" button explaining that users register on their device.
- Recovery codes: show whether codes exist, view them, generate the first set,
  rotate them with a confirmation that old codes stop working, copy one code,
  copy all and download a `.txt`.
- Recovery-code generation is disabled with a tooltip while MFA is off for the
  user, because codes cannot pass any challenge in that state. The MFA toggle
  remains on the user overview.
- The screen is admin-scoped (`users.read` / `users.write`), so it performs no
  MFA re-authentication challenge. The Worker returns the codes to an
  authorized administrator.

## 2. Verified existing: monitors

No Console change was required at this HEAD; the list, create, edit, delete and
usage screens already call the write routes the Worker now dispatches.

| Piece                                          | File                                                                                                                                       |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| Layout, list and alerts tabs                   | `routes/_public/projects.$projectId.monitors.tsx`, `.index.tsx`, `.alerts.tsx`                                                             |
| Create dialog for every monitor type           | `components/pages/projects/$projectId/monitors/CreateMonitor.tsx` with `ProbeFields.tsx` and `RuleFields.tsx`                              |
| Edit, pause, resume and delete                 | `components/pages/projects/$projectId/monitors/MonitorDrawer.tsx` and `Monitors.tsx`                                                       |
| Usage charts                                   | `components/pages/projects/$projectId/monitors/RuleChart.tsx`                                                                              |
| Hooks                                          | `lib/react-query/hooks/monitors.ts` (`useCreateMonitor`, `useUpdateMonitor`, `useDeleteMonitor`, `useMonitors`, `alertSeriesQueryOptions`) |
| Hand-written client (no published SDK service) | `lib/appwrite/monitors/service.ts`                                                                                                         |

API calls:

- `GET`, `POST /v1/monitors`
- `POST /v1/monitors/{usage,http,dns,tcp,smtp}`
- `GET`, `DELETE /v1/monitors/:monitorId`
- `GET /v1/monitors/usage`, `GET /v1/monitors/usage/:monitorId`
- `PUT /v1/monitors/{usage,http,dns,tcp,smtp}/:monitorId`
- `GET /v1/alerts`, `GET`, `PATCH /v1/alerts/:alertId`
- Usage series come from `GET /v1/usage/events` and `GET /v1/usage/gauges`.

Caveats: the `alerts` feature is off in both Console profiles, so the screens
are hidden by default and must be enabled from the debug feature flags. Metrics
that have no local usage source render an empty series rather than an error.

## 3. Verified existing: project SMTP and LDAP

| Screen                      | Files                                                                                                                                                                                                                                 | API calls                                               |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| SMTP configuration and test | `routes/_public/projects.$projectId.settings.smtp.tsx`; `components/pages/projects/$projectId/settings/View.tsx`; `settings/SMTP.tsx`; `settings/_components/SendSMTPTestDialog.tsx`; `lib/react-query/hooks/smtp.ts`                 | `PATCH /v1/project/smtp`, `POST /v1/project/smtp/tests` |
| LDAP configuration and test | `routes/_public/projects.$projectId.settings.identity-servers.ldap.tsx`; `settings/identity-servers/Layout.tsx`; `settings/identity-servers/LDAP.tsx`; `settings/_components/TestLDAPConnection.tsx`; `lib/react-query/hooks/ldap.ts` | `PATCH /v1/project/ldap`, `POST /v1/project/ldap/tests` |

Both screens save the form, then run the test against the saved configuration
(the LDAP dialog says unsaved edits are not included). The test routes contact
a real SMTP or LDAP server, so a deployment without one cannot prove success.

## 4. Verified existing: video profiles

| Piece                        | File                                                                                                                                                          |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Route                        | `routes/_public/projects.$projectId.videos.profiles.tsx`                                                                                                      |
| List, create, update, delete | `components/pages/projects/$projectId/videos/profiles/View.tsx`, `videos/_components/CreateProfile.tsx`, `ProfilesListTable.tsx`                              |
| Hooks                        | `lib/react-query/hooks/videos.ts` (`videoProfilesQueryOptions`, `useVideoProfiles`, `useSaveVideoProfile`, `useCreateVideoProfiles`, `useDeleteVideoProfile`) |

API calls: `GET`, `POST /v1/project/videos/profiles`; `PATCH`,
`DELETE /v1/project/videos/profiles/:profileId` (the Worker also serves the
`/v1/projects/:projectId/...` aliases).

Caveat: `videos` is off in both profiles and is a preview experiment, so the
route is hidden unless the flag is enabled. The video-profile API is still
marked preview-only in the SDK audit.

## 5. Verified existing: templates and template/VCS deployments

| Entry point                     | Files                                                                                                                                                                                 | API calls                                                                                        |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Function template catalog       | `routes/_public/projects.$projectId.functions.templates.tsx`; `components/pages/projects/$projectId/functions/templates/View.tsx`; `lib/react-query/hooks/functions.ts`               | `GET /v1/functions/templates`, `GET /v1/functions/templates/:templateId`                         |
| Create function from template   | `routes/_public/projects.$projectId.functions.create.template.$templateId.tsx`; `functions/create/TemplateConfigView.tsx`                                                             | `GET /v1/functions/templates/:templateId`, `POST /v1/functions/:functionId/deployments/template` |
| Create function from repository | `routes/_public/projects.$projectId.functions.create.repository.$repository.tsx`; `functions/create/RepositoryConfigView.tsx`                                                         | `POST /v1/functions/:functionId/deployments/vcs`                                                 |
| Site template gallery           | `routes/_public/projects.$projectId.sites.create.index.tsx`; `sites/create/CreateSiteView.tsx`; `sites/_components/SiteTemplateGallery.tsx`; `sites/_components/SiteTemplateCard.tsx` | `GET /v1/sites/templates`                                                                        |
| Create site from template       | `routes/_public/projects.$projectId.sites.create.templates.$template.tsx`; `sites/create/TemplateConfigView.tsx`; `lib/react-query/hooks/sites.ts`                                    | `GET /v1/sites/templates/:templateId`, `POST /v1/sites/:siteId/deployments/template`             |
| Create site from repository     | `routes/_public/projects.$projectId.sites.create.repositories.$installationId.$repositoryId.tsx`; `sites/create/RepositoryConfigView.tsx`                                             | `POST /v1/sites/:siteId/deployments/vcs`                                                         |
| Deployments tab Git action      | `components/pages/projects/$projectId/{functions,sites}/Layout.tsx`; `shared/CreateGitDeploymentModal.tsx`; `shared/CreateDeploymentContext.tsx`                                      | `functions.createVcsDeployment` / `sites.createVcsDeployment` through `POST .../deployments/vcs` |

Sites has no standalone `/sites/templates` list route in this Console; the
catalog is the template gallery inside the create wizard, which is the
reference design. Functions has both a standalone catalog route and the wizard
entry point.

## 6. Self-hosted guards for the two Cloud-only routes

Both guards are present in `HEAD`. They were verified and not edited again:

| Route                                                       | Guard                                                                                | Behavior                                                                                                            |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------- |
| `/projects/$projectId/stores` (and its `stores/*` children) | `routes/_public/projects.$projectId.stores.tsx` `beforeLoad` with `isCloudProfile()` | Redirects to `/projects/$projectId/overview` before any child loader can call the Cloud `apps` distribution service |
| `/domains/continue`                                         | `routes/domains.continue.tsx` `beforeLoad` with `isCloudProfile()`                   | Redirects to `/account` instead of starting the Cloud domain checkout flow                                          |

`SelfHostedRouteRedirect` and `isSelfHostedAllowedPath` remain the outer gate
for self-hosted deployments.

## 7. Remaining gaps and follow-ups

1. **Passkey creation has no admin API.** The PHP reference and the Worker expose
   only list/get/patch/delete under `/v1/users/:userId/passkeys`; registration
   is the account ceremony. The new screen shows this explicitly. A true admin
   "create" would need a Worker route plus a WebAuthn ceremony run on the
   user's device, and is not implementable in the Console alone.
2. **Security is not a user-detail tab.** It is reachable from the row context
   menu and the `?view=security` URL. Add it to the tab list in
   `auth/users/View.tsx` once that file is free from the accessibility/i18n
   edits. The same change would give it a direct tab entry instead of the
   search parameter.
3. **No i18n dictionary entries.** Every new string is wrapped in `t()` and
   falls back to English. The `he` and `ja` dictionaries are intentionally not
   edited here because they are owned by the i18n agent. Run the coverage
   check and `bun run i18n:audit:he` / `bun run i18n:audit:ja` after adding the
   keys.
4. **Templates and VCS deployments can still fail at runtime.** The routes are
   dispatched, but `compute/remote.rs` returns `501` when a template deployment
   targets a connected repository because the open-runtimes jobs service is
   unavailable, and a VCS build result is acknowledged with `204` without being
   applied. The Console screens are correct; the backend behavior remains
   partial (`api-mapping.md`, Functions and Sites sections).
5. **SMTP and LDAP test routes need live servers.** The configuration screens
   save and call the test routes, but only a deployment with a reachable SMTP
   or LDAP server can prove the test path.
6. **Monitor and video screens are behind flags.** Monitors need `alerts` and
   video profiles need `videos`; both are off in the default profiles. Monitor
   usage charts render empty for metrics without a local usage source, and the
   monitor create/edit/delete path depends on the hand-written Monitors client
   because no published Console SDK carries that service yet.
7. **Admin MFA authenticator delete only accepts TOTP.** The user overview can
   remove a TOTP factor, but the Worker rejects `email` and `phone` types. That
   is unchanged by this work and is documented in `console-ui-coverage.md`.
8. **Passkey list pagination.** The screen reads the first page only. The Worker
   caps passkeys per user, so this is sufficient today; a per-user page size
   larger than the cap would require adding query state.
9. **No whole-app type or browser verification.** Bun and `node_modules` are
   absent, so the usual `bun run check`, `bun run lint`, `bun run dev` and
   Playwright runs were not possible. A focused `tsc` run against the pinned
   SDK and the new hooks module passed; see "Validation performed". UI props
   were checked against the local components by reading their signatures, not
   by a full type-check.

## 8. Validation performed

Static checks on the new and changed files:

```sh
node --experimental-strip-types --check src/lib/react-query/hooks/user-security.ts
npx --yes esbuild@0.25.0 src/components/pages/projects/\$projectId/auth/users/Security.tsx \
  --loader:.tsx=tsx --outfile=/dev/null --log-level=warning
npx --yes esbuild@0.25.0 src/routes/_public/projects.\$projectId.auth.users.\$userId.tsx \
  --loader:.tsx=tsx --outfile=/dev/null --log-level=warning
npx --yes esbuild@0.25.0 src/components/pages/projects/\$projectId/auth/_components/UserContextMenu.tsx \
  --loader:.tsx=tsx --outfile=/dev/null --log-level=warning
npx --yes esbuild@0.25.0 src/lib/react-query/hooks/user-security.ts \
  --loader:.ts=ts --outfile=/dev/null --log-level=warning
npx --yes prettier@3.6.2 --check \
  src/components/pages/projects/\$projectId/auth/users/Security.tsx \
  src/routes/_public/projects.\$projectId.auth.users.\$userId.tsx \
  src/components/pages/projects/\$projectId/auth/_components/UserContextMenu.tsx \
  src/lib/react-query/hooks/user-security.ts \
  src/lib/react-query/hooks/index.ts
```

Results: esbuild parsed every file, `node --check` accepted the hook module and
Prettier reported no formatting issues. A focused TypeScript check against the
exact pinned Console SDK tarball (`@appwrite.io/console@c578c501…`) validated
the six admin calls and their `Models.PasskeyList`, `Models.Passkey` and
`Models.MfaRecoveryCodes` return types; the same check ran on
`user-security.ts` with the SDK stubbed to the real `Users` service type and
passed. `tsc` over the whole Console, ESLint, the Vite build and Playwright
were not run.

## 9. Files changed by this work

A concurrent process committed the working tree while this task ran. This task
did not create any commit; the code and this document were picked up by those
commits.

Code:

- `apps/console/src/components/pages/projects/$projectId/auth/users/Security.tsx` (new)
- `apps/console/src/lib/react-query/hooks/user-security.ts` (new)
- `apps/console/src/routes/_public/projects.$projectId.auth.users.$userId.tsx`
- `apps/console/src/components/pages/projects/$projectId/auth/_components/UserContextMenu.tsx`
- `apps/console/src/lib/react-query/hooks/index.ts`

Documentation:

- `docs/console-feature-gaps.md` (this file)

Not modified by this work but relevant and verified:

- `apps/console/src/routes/_public/projects.$projectId.stores.tsx` (guard)
- `apps/console/src/routes/domains.continue.tsx` (guard)

## 10. Follow-up completion (2026-11-25)

This section supersedes the remaining items 2, 3, 6 (partly), 8 and 9 below.

### Security tab

- The Security screen is a real user-detail tab at
  `/projects/$projectId/auth/users/$userId/security`, rendered by
  `components/pages/projects/$projectId/auth/users/View.tsx`.
- The old `?view=security` URL redirects to the tab, so the context-menu links
  from the previous iteration and any bookmark keep working.
- `Security.tsx` now exports `SecurityTab` (cards only); the standalone
  `SecurityView` and its duplicate header are gone.
- Recovery-code state handling:
  - generation is disabled while the current state is loading or unreadable,
    with the reason in the tooltip;
  - a `409` from the create route refreshes the query and reports that codes
    already exist instead of a generic failure;
  - an empty create/rotate response refreshes the read state and reports a
    failure instead of opening an empty dialog;
  - the view/regenerate actions remain available when cached codes exist.
- The delete and regenerate dialogs now translate their titles and confirm
  labels.

### Monitors and video profiles

- Monitors render a retry state when the list request fails before any data
  exists, instead of the first-run empty state. A stale list stays visible with
  an inline "could not refresh" notice and a retry action.
- Video-profile bulk delete uses `Promise.allSettled`: every profile is
  attempted, partial success is reported, the failed ids stay selected for a
  retry, and the list refetches in `onSettled`.
- The create-profile dialog selects the first codec the server reports when the
  default codec is not enabled.

### Templates and VCS deployments

- Both template configuration screens render an explicit error state with a
  retry when the template read fails, instead of an endless spinner or a
  generic "not found".
- The site template route loader catches a failed template read so the screen
  can render that retry state.
- Connecting a repository during a template deployment is disabled with an
  "Unavailable" badge and an inline explanation. The Worker returns `501` for
  template deployments into a resource that already has
  `providerRepositoryId`; the Console no longer creates the resource and then
  fails.
- The shared Git deployment dialog:
  - shows an inline retry when the linked repository or its branches cannot be
    loaded for a reason other than the installation itself;
  - keeps a `501` response in an explicit "Deployment not created" state with
    the server message, instead of a toast that disappears while the dialog is
    still open.

### Self-hosted guards

- Organization-domain reads from project settings, site domains and
  function/site domain screens are gated by `isCloudProfile()`. The query also
  disables itself on a self-hosted profile, so no `forConsole.domains` request
  is left to fail silently.
- The existing `stores` and `/domains/continue` guards are covered by the new
  static check, together with firewall, dedicated database, OAuth2 server and
  organization Cloud-only entrances.

### Regression check

`apps/console/scripts/check-console-route-guards.mjs` runs on plain Node and
asserts the guard list, the Security tab wiring and the generated route tree.
`docs/console-route-guards.md` documents it:

```sh
cd apps/console
node scripts/check-console-route-guards.mjs
```

### i18n

36 new keys per language were added for the strings above, using the existing
glossary. Results:

```text
he: 15527 entries, 0 duplicate keys, 0 conflicting
ja: 15535 entries, 0 duplicate keys, 0 conflicting
Hebrew i18n audit: no issues found.
i18n audit (ja): no issues found
```

The changed screens have no missing `t()` keys in either language.

### Validation performed

No Bun build, ESLint, `tsc`, dev server or browser run was possible. The changed
files were parsed with esbuild, the new Node check ran, the dictionary
duplicate/conflict check and both language audits passed, and Prettier was run
on every changed source and dictionary file. The page components were checked
against the local component signatures by reading them, not by a full
type-check.

### Remaining

- The Worker still returns `501` for template deployments into a connected
  repository and still acknowledges a signed jobs build result without applying
  it. The Console now explains the first case and no longer offers the broken
  action; the second remains a backend gap.
- There is still no admin passkey creation route; registration stays the
  account self-service ceremony.
- The user overview still deletes only TOTP authenticators because the Worker
  rejects `email` and `phone`.
- A runtime browser pass is still required, as described in section 8.
