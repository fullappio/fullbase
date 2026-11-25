#!/usr/bin/env node
/**
 * Static route-guard and route-resolution check.
 *
 * The Console has no Bun dependency here on purpose: this runs on a clean
 * checkout with `node` only. It does not bundle or import the app; it reads the
 * route sources and the generated route tree the router loads.
 *
 * Run from `apps/console`:
 *   node scripts/check-console-route-guards.mjs
 */

import { readdirSync, readFileSync, statSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const routesRoot = path.join(appRoot, 'src/routes')
const routeTreePath = path.join(appRoot, 'src/routeTree.gen.ts')

let failures = 0
let checks = 0

function check(label, assertion) {
  checks += 1
  try {
    assertion()
    process.stdout.write(`ok   ${label}\n`)
  } catch (error) {
    failures += 1
    process.stdout.write(`FAIL ${label}\n     ${error.message}\n`)
  }
}

function read(relativePath) {
  return readFileSync(path.join(appRoot, relativePath), 'utf8')
}

function includes(file, needle, detail = needle) {
  const text = read(file)
  if (!text.includes(needle)) {
    throw new Error(`${file} does not contain ${JSON.stringify(detail)}`)
  }
}

function matches(file, pattern, detail = String(pattern)) {
  const text = read(file)
  if (!pattern.test(text)) {
    throw new Error(`${file} does not match ${detail}`)
  }
}

function exists(relativePath) {
  if (!statSync(path.join(appRoot, relativePath), { throwIfNoEntry: false })) {
    throw new Error(`${relativePath} does not exist`)
  }
}

function listRouteSources(directory) {
  const entries = readdirSync(directory, { withFileTypes: true })
  return entries.flatMap((entry) => {
    const full = path.join(directory, entry.name)
    if (entry.isDirectory()) return listRouteSources(full)
    if (!/\.(ts|tsx)$/.test(entry.name)) return []
    return [path.relative(routesRoot, full).split(path.sep).join('/')]
  })
}

// ---------------------------------------------------------------------------
// Self-hosted guard rails
// ---------------------------------------------------------------------------

const cloudOnlyGuards = [
  [
    'stores layout',
    'src/routes/_public/projects.$projectId.stores.tsx',
    ['isCloudProfile()', "to: '/projects/$projectId/overview'"],
  ],
  [
    'domain purchase continuation',
    'src/routes/domains.continue.tsx',
    ['isCloudProfile()', "to: '/account'"],
  ],
  [
    'organization domain continuation redirect',
    'src/routes/_public/organizations.$orgId.domains.continue.tsx',
    ["to: '/domains/continue'"],
  ],
  [
    'organization domain purchase',
    'src/routes/_public/organizations.$orgId.domains.buy.tsx',
    ['isCloudProfile()'],
  ],
  [
    'organization domain transfer-in',
    'src/routes/_public/organizations.$orgId.domains.transfer-in.tsx',
    ['isCloudProfile()'],
  ],
  [
    'organization marketplace',
    'src/routes/_public/organizations.$orgId.marketplace.tsx',
    ['isCloudProfile()'],
  ],
  [
    'organization apps',
    'src/routes/_public/organizations.$orgId.apps.tsx',
    ['isCloudProfile()'],
  ],
  [
    'organization OAuth apps',
    'src/routes/_public/organizations.$orgId.settings.oauth-apps.tsx',
    ['isCloudProfile()'],
  ],
  [
    'project firewall',
    'src/routes/_public/projects.$projectId.firewall.tsx',
    ['isCloudProfile()'],
  ],
  [
    'project settings firewall',
    'src/routes/_public/projects.$projectId.settings.firewall.tsx',
    ['isCloudProfile()'],
  ],
  [
    'function firewall',
    'src/routes/_public/projects.$projectId.functions.$functionId.firewall.tsx',
    ['isCloudProfile()'],
  ],
  [
    'site firewall',
    'src/routes/_public/projects.$projectId.sites.$siteId.firewall.tsx',
    ['isCloudProfile()'],
  ],
  [
    'dedicated MySQL database',
    'src/routes/_public/projects.$projectId.databases.mysql.$databaseId.tsx',
    ['isCloudProfile()'],
  ],
  [
    'dedicated Postgres database',
    'src/routes/_public/projects.$projectId.databases.postgres.$databaseId.tsx',
    ['isCloudProfile()'],
  ],
  [
    'project OAuth2 server index',
    'src/routes/_public/projects.$projectId.auth.oauth2-server.tsx',
    ['canAccessProjectOAuth2Server'],
  ],
  [
    'project OAuth2 server apps',
    'src/routes/_public/projects.$projectId.auth.oauth2-server.apps.tsx',
    ['canAccessProjectOAuth2Server'],
  ],
]

for (const [label, file, needles] of cloudOnlyGuards) {
  check(`self-hosted guard: ${label}`, () => {
    exists(file)
    for (const needle of needles) includes(file, needle)
  })
}

check('self-hosted: organization domains stay a Cloud-only read', () => {
  includes(
    'src/lib/react-query/hooks/domains.ts',
    'enabled: !!organizationId && isCloudProfile()',
  )
  includes(
    'src/routes/_public/projects.$projectId.settings.domains.tsx',
    'isCloudProfile()',
  )
  includes(
    'src/routes/_public/projects.$projectId.sites.$siteId.domains.tsx',
    'isCloudProfile()',
  )
})

check('self-hosted: the outer redirect uses the allowed-path policy', () => {
  includes(
    'src/components/global/auth/SelfHostedRouteRedirect.tsx',
    'isSelfHostedAllowedPath',
  )
  includes('src/lib/self-hosted-route-access.ts', 'isConsoleAreaPath(path)')
  includes('src/lib/marketing/marketing-route-shell.ts', "'projects',")
})

// ---------------------------------------------------------------------------
// User detail security tab and route resolution
// ---------------------------------------------------------------------------

const securityRouteFile =
  'src/routes/_public/projects.$projectId.auth.users.$userId.security.tsx'
const securityRouteId =
  '/_public/projects/$projectId/auth/users/$userId/security'
const securityPublicPath = '/projects/$projectId/auth/users/$userId/security'

check('security tab route exists and is registered', () => {
  exists(securityRouteFile)
  includes(securityRouteFile, `createFileRoute(\n  '${securityRouteId}',`)
  includes(securityRouteFile, 'component: UserSecurityPage')
})

check('security tab is linked from the user detail tabs', () => {
  includes(
    'src/components/pages/projects/$projectId/auth/users/View.tsx',
    "id: 'security'",
  )
  includes(
    'src/components/pages/projects/$projectId/auth/users/View.tsx',
    `to: '${securityPublicPath}'`,
  )
  includes(
    'src/components/pages/projects/$projectId/auth/users/View.tsx',
    '<SecurityTab',
  )
  matches(
    'src/components/pages/projects/$projectId/auth/users/View.tsx',
    /\[\s*'memberships',\s*'identities',\s*'targets',\s*'sessions',\s*'security',\s*\]\.includes\(tabFromPath\)/,
    'the active-tab list includes the security segment',
  )
})

check('security tab is linked from the user row context menu', () => {
  includes(
    'src/components/pages/projects/$projectId/auth/_components/UserContextMenu.tsx',
    `to: '${securityPublicPath}'`,
  )
})

check('legacy ?view=security links redirect to the tab', () => {
  includes(
    'src/routes/_public/projects.$projectId.auth.users.$userId.tsx',
    "search.view !== 'security'",
  )
  includes(
    'src/routes/_public/projects.$projectId.auth.users.$userId.tsx',
    `to: '${securityPublicPath}'`,
  )
  const text = read(
    'src/routes/_public/projects.$projectId.auth.users.$userId.tsx',
  )
  if (text.includes('SecurityView')) {
    throw new Error('the legacy search view still imports SecurityView')
  }
})

check('generated route tree imports and registers the security route', () => {
  includes(
    'src/routeTree.gen.ts',
    "from './routes/_public/projects.$projectId.auth.users.$userId.security'",
  )
  includes('src/routeTree.gen.ts', `'${securityRouteId}': {`)
  includes('src/routeTree.gen.ts', `fullPath: '${securityPublicPath}'`)
})

check('every route source has a module in the generated tree', () => {
  const routeTree = readFileSync(routeTreePath, 'utf8')
  const missing = listRouteSources(routesRoot).filter((relative) => {
    const modulePath = `./routes/${relative.replace(/\.(ts|tsx)$/, '')}`
    return !routeTree.includes(`from '${modulePath}'`)
  })
  if (missing.length > 0) {
    throw new Error(
      `routeTree.gen.ts is missing ${missing.length} module(s): ${missing.join(', ')}`,
    )
  }
})

if (failures > 0) {
  process.stderr.write(
    `\n${failures} of ${checks} route guard checks failed.\n`,
  )
  process.exit(1)
}

process.stdout.write(`\nAll ${checks} route guard checks passed.\n`)
