# Console route-guard check

`apps/console/scripts/check-console-route-guards.mjs` is a static check for the
self-hosted route guards and for route resolution of the user detail tabs. It
runs with plain Node and needs neither Bun nor installed dependencies.

## Run it

```sh
cd apps/console
node scripts/check-console-route-guards.mjs

# or through the package script
npm run check:route-guards
```

Expected output ends with:

```text
All 24 route guard checks passed.
```

The script exits `1` on the first failed group and prints every failure with the
file and the missing text, so it can be a CI step without extra tooling.

## What it checks

### Self-hosted guards

Every Cloud-only entrance must resolve its profile before a child loader can
call a Cloud control-plane API:

| Entrance                                                             | Expected guard                                                |
| -------------------------------------------------------------------- | ------------------------------------------------------------- |
| `/projects/$projectId/stores` and children                           | `isCloudProfile()` → project overview                         |
| `/domains/continue`                                                  | `isCloudProfile()` → `/account`                               |
| `/_public/organizations/$orgId/domains/continue`                     | redirect to `/domains/continue`                               |
| Organization domains buy, transfer-in, marketplace, apps, OAuth apps | `isCloudProfile()`                                            |
| Project firewall, settings firewall, function/site firewall          | `isCloudProfile()`                                            |
| Dedicated MySQL/PostgreSQL database routes                           | `isCloudProfile()`                                            |
| Project OAuth2 server index and apps                                 | `canAccessProjectOAuth2Server`                                |
| Project settings domains and site domains loaders                    | organization-domain read gated by `isCloudProfile()`          |
| `SelfHostedRouteRedirect`                                            | uses `isSelfHostedAllowedPath`; `projects` is an allowed area |

The organization-domain query itself also has `enabled: !!organizationId &&
isCloudProfile()`, so a stray component read cannot reach
`sdk.forConsole.domains` on a self-hosted profile.

### User detail tabs and routes

The check asserts that:

- the `.../auth/users/$userId/security` route source exists and declares the
  matching `createFileRoute` id;
- `View.tsx` lists the Security tab, links to the route, and renders
  `SecurityTab`;
- the user row context menu and the legacy `?view=security` redirect both target
  the tab route;
- `routeTree.gen.ts` imports the new route and registers the public and internal
  paths;
- every file under `src/routes` has a matching import in the generated tree, so
  a new route cannot ship unregistered.

## Validation limits

The script reads sources and the generated tree; it does not import or bundle
the app, start a Worker, or open a browser. A full UI check still needs Bun,
`apps/console/node_modules`, a running backend and Playwright. The script is the
offline regression gate for the guards and tab wiring, not a substitute for that
run.

## Related checks

```sh
# Dictionary duplicates and conflicts (Node fallback, no Bun)
cd apps/console
node scripts/i18n-check-dictionaries.ts --strict
node --experimental-strip-types scripts/i18n-audit-he.ts
node --experimental-strip-types scripts/i18n-audit-ja.ts
```
