/**
 * Candidate screens: the Console's main journeys against the local Rust Worker.
 *
 * What it proves: each step drives the real Console UI against a Worker served
 * by `wrangler dev --local` (Miniflare/workerd, local D1/R2/DO), asserts the
 * visible outcome, and saves a full-page screenshot. Nothing is mocked; a
 * failed step records the failing Worker calls (method, path, status, body).
 *
 * Prerequisites: a running Worker and Console dev server. The harness
 * `scripts/candidate-screens.sh` starts both, runs this spec and writes
 * `report.md`.
 *
 * Command (from apps/console, both servers already running):
 *   CANDIDATE_SHOTS_DIR=/tmp/opencode/console-shots \
 *   node node_modules/.bin/playwright test --config playwright.candidate.config.ts
 *
 * Production lane: with CANDIDATE_SIGN_IN_EMAIL_FILE and
 * CANDIDATE_SIGN_IN_PASSWORD_FILE set (plus CANDIDATE_CONSOLE_URL and
 * CANDIDATE_API_URL pointing at the deployed hosts), journey 01 signs in to the
 * existing console account and creates a throwaway project instead of signing up.
 *
 * Journeys run in file order in one worker and are independent tests: a
 * failed journey is reported and the next one still runs. Shared state (the
 * account, organization and project) is kept in `<shots>/run-state.json`.
 */
import fs from 'node:fs'
import path from 'node:path'
import type { Browser, BrowserContext, Page, Response } from '@playwright/test'
import { expect, test } from '@playwright/test'
import { E2E_VIEWPORT } from './config/viewport'
import {
  installCommunitySupportWizardHandler,
  seedAcceptedCookieConsent,
} from './helpers/cookie-banner'

const SHOTS = process.env.CANDIDATE_SHOTS_DIR || '/tmp/opencode/console-shots'
const API = (
  process.env.CANDIDATE_API_URL || 'http://localhost:18900/v1'
).replace(/\/$/, '')
const API_ORIGIN = new URL(API).origin
const STATE_FILE = path.join(SHOTS, 'run-state.json')
const AUTH_FILE = path.join(SHOTS, 'auth-state.json')
const STEPS_FILE = path.join(SHOTS, 'steps.jsonl')
const NETWORK_FILE = path.join(SHOTS, 'network.jsonl')
const SLOW = 240_000

type RunState = {
  email: string
  password: string
  name: string
  orgId?: string
  projectId?: string
  projectName?: string
  userId?: string
  databaseId?: string
  tableId?: string
  bucketId?: string
  fileId?: string
}

type ApiCall = {
  at: number
  method: string
  path: string
  status: number
  body?: string
  requestBody?: string
}

fs.mkdirSync(SHOTS, { recursive: true })

function readState(): RunState {
  return JSON.parse(fs.readFileSync(STATE_FILE, 'utf8')) as RunState
}

function writeState(patch: Partial<RunState>): RunState {
  const next = {
    ...(fs.existsSync(STATE_FILE) ? readState() : {}),
    ...patch,
  } as RunState
  fs.writeFileSync(STATE_FILE, JSON.stringify(next, null, 2))
  return next
}

function requireState<K extends keyof RunState>(
  key: K,
): NonNullable<RunState[K]> {
  if (!fs.existsSync(STATE_FILE))
    throw new Error('run-state.json missing: the sign-up journey did not run')
  const value = readState()[key]
  test.skip(
    !value,
    `${String(key)} is missing: an earlier journey failed before creating it`,
  )
  return value as NonNullable<RunState[K]>
}

/** Records every Worker call; keeps the body of each 4xx/5xx answer. */
class NetworkLog {
  readonly calls: ApiCall[] = []
  private pending: Promise<void>[] = []

  attach(page: Page) {
    page.on('response', (response) => this.pending.push(this.record(response)))
    page.on('requestfailed', (request) => {
      if (!request.url().startsWith(API_ORIGIN)) return
      const url = new URL(request.url())
      const call: ApiCall = {
        at: Date.now(),
        method: request.method(),
        path: url.pathname + url.search,
        status: 0,
        body: request.failure()?.errorText ?? 'request failed',
      }
      this.calls.push(call)
      fs.appendFileSync(NETWORK_FILE, JSON.stringify(call) + '\n')
    })
  }

  private async record(response: Response) {
    const url = new URL(response.url())
    if (url.origin !== API_ORIGIN) return
    const method = response.request().method()
    if (method === 'OPTIONS') return
    const call: ApiCall = {
      at: Date.now(),
      method,
      path: decodeURIComponent(url.pathname + url.search),
      status: response.status(),
    }
    if (response.status() >= 400) {
      call.body = (await response.text().catch(() => '')).slice(0, 1500)
      const sent = response.request().postData()
      if (sent) {
        // Credentials never reach the report.
        call.requestBody = sent
          .replace(/("(?:password|secret|token)"\s*:\s*")[^"]*"/gi, '$1***"')
          .slice(0, 800)
      }
    }
    this.calls.push(call)
    fs.appendFileSync(NETWORK_FILE, JSON.stringify(call) + '\n')
  }

  async failuresSince(at: number): Promise<ApiCall[]> {
    await Promise.allSettled(this.pending)
    return this.calls.filter(
      (call) => call.at >= at && (call.status >= 400 || call.status === 0),
    )
  }
}

type Session = { context: BrowserContext; page: Page; net: NetworkLog }

async function openSession(
  browser: Browser,
  options?: { fresh?: boolean },
): Promise<Session> {
  const context = await browser.newContext({
    baseURL: process.env.CANDIDATE_CONSOLE_URL || 'http://localhost:18901',
    viewport: E2E_VIEWPORT,
    screen: E2E_VIEWPORT,
    storageState:
      !options?.fresh && fs.existsSync(AUTH_FILE) ? AUTH_FILE : undefined,
  })
  await seedAcceptedCookieConsent(context)
  const page = await context.newPage()
  await installCommunitySupportWizardHandler(page)
  const net = new NetworkLog()
  net.attach(page)
  return { context, page, net }
}

/**
 * Run one step: execute its assertions, screenshot the page whatever the
 * outcome, and append the result (with any failing Worker calls) to steps.jsonl.
 */
async function step(
  session: Session,
  journey: string,
  id: string,
  title: string,
  body: () => Promise<void>,
): Promise<void> {
  const startedAt = Date.now()
  let error: unknown
  try {
    await body()
  } catch (caught) {
    error = caught
  }
  const { page, net } = session
  await page.waitForTimeout(400).catch(() => undefined)
  const screenshot = path.join(SHOTS, `${id}.png`)
  await page
    .screenshot({ path: screenshot, fullPage: true })
    .catch(() => undefined)
  const failedCalls = await net.failuresSince(startedAt)
  const entry = {
    journey,
    id,
    title,
    status: error ? 'fail' : 'pass',
    screenshot,
    url: page.url(),
    durationMs: Date.now() - startedAt,
    error: error
      ? String((error as Error).message ?? error)
          .split('\n')
          .slice(0, 12)
          .join('\n')
      : undefined,
    failedCalls,
  }
  fs.appendFileSync(STEPS_FILE, JSON.stringify(entry) + '\n')
  if (error) throw error
}

/** Wait for one Worker call and fail with its answer when it is not 2xx. */
async function expectApiCall(
  page: Page,
  method: string,
  pathPattern: RegExp,
  action: () => Promise<void>,
): Promise<Response> {
  const responsePromise = page.waitForResponse(
    (response) => {
      const url = new URL(response.url())
      return (
        url.origin === API_ORIGIN &&
        response.request().method() === method &&
        pathPattern.test(url.pathname)
      )
    },
    { timeout: SLOW },
  )
  await action()
  const response = await responsePromise
  if (!response.ok()) {
    throw new Error(
      `${method} ${new URL(response.url()).pathname} -> ${response.status()} ${(await response.text()).slice(0, 800)}`,
    )
  }
  return response
}

async function settle(page: Page) {
  await expect(page.locator('[data-fullscreen-loader]')).toHaveCount(0, {
    timeout: SLOW,
  })
}

async function visit(page: Page, url: string) {
  await page.goto(url, { waitUntil: 'domcontentloaded', timeout: SLOW })
  await settle(page)
}

async function noErrorPage(page: Page) {
  await expect(
    page.getByRole('heading', { name: 'Error', exact: true }),
  ).toHaveCount(0)
  await expect(page.getByText(/Something went wrong/i)).toHaveCount(0)
}

const unique = Date.now().toString(36)

// Production lane: sign in to an existing console account instead of signing up.
// The credentials are read from files (never from the environment or argv) and
// never written to the run state, the network log or a screenshot.
const SIGN_IN_EMAIL_FILE = process.env.CANDIDATE_SIGN_IN_EMAIL_FILE
const SIGN_IN_PASSWORD_FILE = process.env.CANDIDATE_SIGN_IN_PASSWORD_FILE
const SIGN_IN = Boolean(SIGN_IN_EMAIL_FILE && SIGN_IN_PASSWORD_FILE)

test.describe('candidate screens', () => {
  test('01 console sign-in and project (existing account)', async ({
    browser,
  }) => {
    test.skip(!SIGN_IN, 'sign-up lane: journey 01 below runs instead')
    const journey = 'Console: sign-in, project'
    const email = fs.readFileSync(SIGN_IN_EMAIL_FILE!, 'utf8').trim()
    const password = fs.readFileSync(SIGN_IN_PASSWORD_FILE!, 'utf8').trim()
    writeState({ email: '(existing account)', password: '***', name: '' })
    const session = await openSession(browser, { fresh: true })
    const { page } = session

    await step(session, journey, '01-sign-in-form', 'Sign-in form', async () => {
      await visit(page, '/sign-in')
      await expect(
        page.getByRole('heading', { name: 'Welcome back' }),
      ).toBeVisible({ timeout: SLOW })
      await expect(page.locator('input[name="email"]')).toBeEditable()
      await expect(
        page.getByRole('button', { name: 'Login', exact: true }),
      ).toBeVisible()
    })

    await step(
      session,
      journey,
      '02-signed-in-landing',
      'Signed in, landed on the organization',
      async () => {
        await page.locator('input[name="email"]').fill(email)
        await page.locator('input[name="password"]').fill(password)
        await expectApiCall(page, 'POST', /\/v1\/account\/sessions\/email$/, () =>
          page.getByRole('button', { name: 'Login', exact: true }).click(),
        )
        await page.waitForURL(/\/organizations\/[^/]+/, { timeout: SLOW })
        await settle(page)
        const orgId = new URL(page.url()).pathname.split('/')[2]
        writeState({ orgId })
        await noErrorPage(page)
        await page.context().storageState({ path: AUTH_FILE })
      },
    )

    await step(
      session,
      journey,
      '03-create-project',
      'Project created through the dialog',
      async () => {
        const projectName = `Prod E2E ${unique}`
        const dialog = page.getByRole('dialog')
        if (!(await dialog.isVisible().catch(() => false))) {
          await page
            .getByRole('button', { name: 'Create project', disabled: false })
            .first()
            .click()
        }
        await expect(dialog.locator('#name')).toBeVisible({ timeout: SLOW })
        await dialog.locator('#name').fill(projectName)
        const response = await expectApiCall(
          page,
          'POST',
          /\/v1\/(projects|organization\/projects)\/?$/,
          () =>
            dialog.getByRole('button', { name: 'Create', exact: true }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ projectId: body.$id, projectName })
        await page.waitForURL(new RegExp(`/projects/${body.$id}`), {
          timeout: SLOW,
        })
        await settle(page)
      },
    )

    await step(
      session,
      journey,
      '04-project-overview',
      'Project overview renders',
      async () => {
        const { projectId, projectName } = readState()
        await visit(page, `/projects/${projectId}/overview`)
        await noErrorPage(page)
        await expect(page.getByText(projectName!).first()).toBeVisible({
          timeout: SLOW,
        })
        await page.context().storageState({ path: AUTH_FILE })
      },
    )

    await step(
      session,
      journey,
      '05-organization-projects',
      'Organization lists the project',
      async () => {
        const { orgId, projectName } = readState()
        await visit(page, `/organizations/${orgId}`)
        await noErrorPage(page)
        await expect(page.getByText(projectName!).first()).toBeVisible({
          timeout: SLOW,
        })
      },
    )

    await session.context.close()
  })

  test('01 console account, organization and project', async ({ browser }) => {
    test.skip(SIGN_IN, 'production lane: journey 01 signs in instead')
    const journey = 'Console: sign-up, organization, project'
    const state = writeState({
      email: `candidate-${unique}@local.test`,
      password: `Candidate-${unique}-pass!`,
      name: 'Candidate Admin',
    })
    const session = await openSession(browser, { fresh: true })
    const { page } = session

    await step(
      session,
      journey,
      '01-sign-up-form',
      'Sign-up form filled',
      async () => {
        await visit(page, '/sign-up')
        // First browser visit: the Vite dev server optimizes deps and may reload once.
        await expect(
          page.getByRole('heading', { name: 'Create an account' }),
        ).toBeVisible({ timeout: SLOW })
        await expect(page.locator('input[name="name"]')).toBeEditable({
          timeout: SLOW,
        })
        await page.locator('input[name="name"]').fill(state.name)
        await page.locator('input[name="email"]').fill(state.email)
        await page.locator('input[name="password"]').fill(state.password)
        const terms = page.getByRole('checkbox').first()
        if (await terms.isVisible().catch(() => false)) await terms.check()
        await expect(
          page.getByRole('button', { name: 'Sign up', exact: true }),
        ).toBeEnabled()
      },
    )

    await step(
      session,
      journey,
      '02-signed-up-landing',
      'Account created, landed on the organization',
      async () => {
        await expectApiCall(page, 'POST', /\/v1\/account\/?$/, () =>
          page.getByRole('button', { name: 'Sign up', exact: true }).click(),
        )
        await page.waitForURL(/\/organizations\/[^/]+/, { timeout: SLOW })
        await settle(page)
        const orgId = new URL(page.url()).pathname.split('/')[2]
        writeState({ orgId })
        await noErrorPage(page)
        // A new account gets a personal organization and the first-project dialog.
        await expect(
          page.getByRole('heading', { name: 'Create your first project' }),
        ).toBeVisible({ timeout: SLOW })
        await page.context().storageState({ path: AUTH_FILE })
      },
    )

    await step(
      session,
      journey,
      '03-create-project',
      'First project created through the dialog',
      async () => {
        const projectName = `Candidate Project ${unique}`
        const dialog = page.getByRole('dialog')
        await expect(dialog.locator('#name')).toBeVisible()
        await dialog.locator('#name').fill(projectName)
        const response = await expectApiCall(
          page,
          'POST',
          /\/v1\/(projects|organization\/projects)\/?$/,
          () =>
            dialog.getByRole('button', { name: 'Create', exact: true }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ projectId: body.$id, projectName })
        await page.waitForURL(new RegExp(`/projects/${body.$id}`), {
          timeout: SLOW,
        })
        await settle(page)
      },
    )

    await step(
      session,
      journey,
      '04-project-overview',
      'Project overview renders',
      async () => {
        const { projectId, projectName } = readState()
        await visit(page, `/projects/${projectId}/overview`)
        await noErrorPage(page)
        await expect(page.getByText(projectName!).first()).toBeVisible({
          timeout: SLOW,
        })
        await page.context().storageState({ path: AUTH_FILE })
      },
    )

    await step(
      session,
      journey,
      '05-organization-projects',
      'Organization created at sign-up lists the project',
      async () => {
        const { orgId, projectName } = readState()
        // The self-hosted profile turns multiTenancy off, so the Console offers no
        // "create organization" action; the organization is the one the sign-up
        // bootstrap created (POST /v1/teams). Prove that call and the org page.
        const teamCreate = session.net.calls.find(
          (call) => call.method === 'POST' && call.path === '/v1/teams',
        )
        expect(teamCreate?.status, 'POST /v1/teams during sign-up').toBe(201)
        await visit(page, `/organizations/${orgId}`)
        await noErrorPage(page)
        await expect(
          page.getByRole('heading', { name: 'Personal Projects' }),
        ).toBeVisible({ timeout: SLOW })
        await expect(page.getByText(projectName!).first()).toBeVisible({
          timeout: SLOW,
        })
      },
    )

    await session.context.close()
  })

  test('02 auth users', async ({ browser }) => {
    const journey = 'Auth: users'
    const projectId = requireState('projectId')
    const session = await openSession(browser)
    const { page } = session
    const email = `ada-${unique}@example.com`

    await step(
      session,
      journey,
      '10-users-list-empty',
      'Users list renders',
      async () => {
        await visit(page, `/projects/${projectId}/auth/users`)
        await noErrorPage(page)
        await expect(
          page.getByRole('button', { name: /Create user/i }).first(),
        ).toBeVisible({ timeout: SLOW })
      },
    )

    await step(
      session,
      journey,
      '11-create-user',
      'User created through the drawer',
      async () => {
        await page
          .getByRole('button', { name: /Create user/i })
          .first()
          .click()
        const drawer = page.getByRole('dialog')
        await expect(drawer.locator('#email')).toBeVisible()
        await drawer.locator('#name').fill('Ada Lovelace')
        await drawer.locator('#email').fill(email)
        await drawer.locator('#password').fill('Analytical-engine-1843')
        const response = await expectApiCall(
          page,
          'POST',
          /\/v1\/users\/?$/,
          () => drawer.getByRole('button', { name: /Create user/i }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ userId: body.$id })
        await expect(page.getByRole('dialog')).toHaveCount(0)
      },
    )

    await step(
      session,
      journey,
      '12-users-list',
      'New user listed',
      async () => {
        await visit(page, `/projects/${projectId}/auth/users`)
        await expect(page.getByText(email).first()).toBeVisible({
          timeout: SLOW,
        })
      },
    )

    await step(
      session,
      journey,
      '13-user-detail',
      'User detail opens',
      async () => {
        await page.getByText(email).first().click()
        await page.waitForURL(/\/auth\/users\/[^/]+/, { timeout: SLOW })
        await settle(page)
        await noErrorPage(page)
        await expect(page.getByText('Ada Lovelace').first()).toBeVisible()
        await expect(page.getByText(email).first()).toBeVisible()
      },
    )

    await session.context.close()
  })

  test('03 tablesdb database, table, columns, rows', async ({ browser }) => {
    const journey = 'Databases: TablesDB'
    const projectId = requireState('projectId')
    const session = await openSession(browser)
    const { page } = session
    const databaseName = `candidate_db_${unique}`

    await step(
      session,
      journey,
      '20-databases-list',
      'Databases page renders',
      async () => {
        await visit(page, `/projects/${projectId}/databases`)
        await noErrorPage(page)
        await expect(
          page.getByRole('button', { name: /Create database/i }).first(),
        ).toBeVisible({ timeout: SLOW })
      },
    )

    await step(
      session,
      journey,
      '21-create-database',
      'TablesDB database created',
      async () => {
        await page
          .getByRole('button', { name: /Create database/i })
          .first()
          .click()
        // The Console either opens the create wizard (type cards) or a name dialog.
        const typeCard = page
          .locator('button:not([disabled])')
          .filter({ hasText: /Relational-style database with tables/ })
          .first()
        const nameInput = page
          .locator('#db-name, [role="dialog"] #name')
          .first()
        await expect(typeCard.or(nameInput)).toBeVisible({ timeout: SLOW })
        if (await typeCard.isVisible().catch(() => false)) {
          await typeCard.evaluate((el: HTMLElement) => el.click())
        }
        await expect(nameInput).toBeVisible()
        await nameInput.fill(databaseName)
        const serverless = page
          .locator('table tbody tr')
          .filter({ hasText: /Serverless|Pay as you go/i })
          .first()
        if (await serverless.isVisible().catch(() => false))
          await serverless.click()
        const response = await expectApiCall(
          page,
          'POST',
          /\/v1\/(tablesdb|databases)\/?$/,
          () =>
            page
              .getByRole('button', { name: /^Create( database)?$/ })
              .last()
              .click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ databaseId: body.$id })
        await page.waitForURL(
          new RegExp(`/databases/[^/]+/${body.$id}|/databases/${body.$id}`),
          { timeout: SLOW },
        )
        await settle(page)
        await expect(page.getByText(databaseName).first()).toBeVisible()
      },
    )

    await step(
      session,
      journey,
      '22-create-table',
      'Table created',
      async () => {
        await page.getByRole('button', { name: 'Create table' }).first().click()
        await expect(
          page.getByRole('heading', { name: 'Create table' }),
        ).toBeVisible()
        await page.locator('#name').fill('books')
        const dialog = page.getByRole('dialog')
        const response = await expectApiCall(page, 'POST', /\/tables\/?$/, () =>
          dialog.getByRole('button', { name: 'Create', exact: true }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ tableId: body.$id })
        await expect(page.getByText(/books has been created/)).toBeVisible()
      },
    )

    for (const column of [
      { key: 'title', type: 'Varchar', shot: '23-column-title' },
      { key: 'pages', type: 'Integer', shot: '24-column-pages' },
    ]) {
      await step(
        session,
        journey,
        column.shot,
        `Column ${column.key} (${column.type}) created`,
        async () => {
          const { databaseId, tableId } = readState()
          if (!page.url().includes('/columns')) {
            await visit(
              page,
              `/projects/${projectId}/databases/tablesdb/${databaseId}/tables/${tableId}/columns`,
            )
          }
          await page
            .getByRole('button', { name: 'Create column' })
            .first()
            .click()
          await expect(
            page.getByRole('heading', { name: 'Create Column' }),
          ).toBeVisible()
          await page.locator('#column-key').fill(column.key)
          await page.locator('#column-type').click()
          await page.getByRole('option', { name: column.type }).first().click()
          await expectApiCall(page, 'POST', /\/columns\/[a-z]+\/?$/, () =>
            page.getByRole('button', { name: 'Create Column' }).click(),
          )
          await expect(
            page.getByText('Column created successfully').first(),
          ).toBeVisible()
          await expect(
            page
              .locator('tr, [role="row"]')
              .filter({ hasText: column.key })
              .first(),
          ).toBeVisible()
        },
      )
    }

    for (const row of [
      { title: 'Dune', pages: '412', shot: '25-row-dune' },
      { title: 'Neuromancer', pages: '271', shot: '26-row-neuromancer' },
    ]) {
      await step(
        session,
        journey,
        row.shot,
        `Row "${row.title}" created`,
        async () => {
          const { databaseId, tableId } = readState()
          if (!/\/rows/.test(page.url())) {
            await visit(
              page,
              `/projects/${projectId}/databases/tablesdb/${databaseId}/tables/${tableId}/rows`,
            )
          }
          await page.getByRole('button', { name: 'Create row' }).first().click()
          const drawer = page.getByRole('dialog')
          await expect(drawer).toBeVisible()
          await drawer
            .locator(
              '#title, [name="title"], [data-column="title"] input, [data-column="title"] textarea',
            )
            .first()
            .fill(row.title)
          await drawer
            .locator(
              'input#pages, input[name="pages"], [data-column="pages"] input',
            )
            .first()
            .fill(row.pages)
          await expectApiCall(page, 'POST', /\/rows\/?$/, () =>
            drawer.getByRole('button', { name: 'Create row' }).last().click(),
          )
          await expect(page.getByText(/Row created/).first()).toBeVisible()
        },
      )
    }

    await step(
      session,
      journey,
      '27-rows-grid',
      'Both rows visible in the grid',
      async () => {
        const { databaseId, tableId } = readState()
        await visit(
          page,
          `/projects/${projectId}/databases/tablesdb/${databaseId}/tables/${tableId}/rows`,
        )
        await noErrorPage(page)
        await expect(page.getByText('Dune').first()).toBeVisible({
          timeout: SLOW,
        })
        await expect(page.getByText('Neuromancer').first()).toBeVisible()
        await expect(page.getByText('412').first()).toBeVisible()
      },
    )

    await session.context.close()
  })

  test('04 storage bucket and file', async ({ browser }) => {
    const journey = 'Storage: bucket, upload, preview'
    const projectId = requireState('projectId')
    const session = await openSession(browser)
    const { page } = session
    const bucketName = `candidate-bucket-${unique}`
    const fileName = 'candidate-pixel.png'
    // 1x1 opaque PNG.
    const pixel = Buffer.from(
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==',
      'base64',
    )

    await step(
      session,
      journey,
      '30-storage-list',
      'Storage page renders',
      async () => {
        await visit(page, `/projects/${projectId}/storage`)
        await noErrorPage(page)
        await expect(
          page.getByRole('button', { name: /Create bucket/i }).first(),
        ).toBeVisible({ timeout: SLOW })
      },
    )

    await step(
      session,
      journey,
      '31-create-bucket',
      'Bucket created',
      async () => {
        await page
          .getByRole('button', { name: /Create bucket/i })
          .first()
          .click()
        const dialog = page.getByRole('dialog')
        await dialog.locator('#name').fill(bucketName)
        const response = await expectApiCall(
          page,
          'POST',
          /\/v1\/storage\/buckets\/?$/,
          () =>
            dialog.getByRole('button', { name: 'Create', exact: true }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ bucketId: body.$id })
        await page
          .waitForURL(new RegExp(`/storage/${body.$id}`), { timeout: SLOW })
          .catch(async () => {
            await visit(page, `/projects/${projectId}/storage/${body.$id}`)
          })
        await settle(page)
        await expect(page.getByText(bucketName).first()).toBeVisible()
      },
    )

    await step(
      session,
      journey,
      '32-upload-file',
      'File uploaded',
      async () => {
        await page
          .getByRole('button', { name: /Create file/i })
          .first()
          .click()
        const dialog = page.getByRole('dialog')
        await dialog.locator('input[type="file"]').setInputFiles({
          name: fileName,
          mimeType: 'image/png',
          buffer: pixel,
        })
        const response = await expectApiCall(page, 'POST', /\/files\/?$/, () =>
          dialog.getByRole('button', { name: 'Create', exact: true }).click(),
        )
        const body = (await response.json()) as { $id: string }
        writeState({ fileId: body.$id })
      },
    )

    await step(
      session,
      journey,
      '33-files-list',
      'File listed in the bucket',
      async () => {
        const { bucketId } = readState()
        await visit(page, `/projects/${projectId}/storage/${bucketId}`)
        await expect(page.getByText(fileName).first()).toBeVisible({
          timeout: SLOW,
        })
      },
    )

    await step(
      session,
      journey,
      '34-file-preview',
      'File detail shows a preview served by the Worker',
      async () => {
        const { fileId } = readState()
        const preview = page.waitForResponse(
          (response) =>
            response.url().startsWith(API_ORIGIN) &&
            /\/files\/[^/]+\/(preview|view)/.test(
              new URL(response.url()).pathname,
            ),
          { timeout: SLOW },
        )
        await page.getByText(fileName).first().click()
        const response = await preview
        expect(response.status(), `preview ${response.url()}`).toBe(200)
        await expect(page.getByText(fileId!).first()).toBeVisible()
      },
    )

    await step(
      session,
      journey,
      '35-file-download',
      'Download returns the uploaded bytes',
      async () => {
        const { bucketId, fileId } = readState()
        // The download URL the Console builds (FileInspectorPanel: getFileDownload +
        // withAdminMode), fetched with the browser's session.
        const bytes = await page.evaluate(
          async ({ api, bucketId, fileId, projectId }) => {
            const response = await fetch(
              `${api}/storage/buckets/${bucketId}/files/${fileId}/download?project=${projectId}&mode=admin`,
              {
                credentials: 'include',
                headers: { 'X-Appwrite-Project': projectId },
              },
            )
            return {
              status: response.status,
              length: (await response.arrayBuffer()).byteLength,
            }
          },
          { api: API, bucketId, fileId, projectId },
        )
        expect(bytes.status).toBe(200)
        expect(bytes.length).toBe(pixel.length)
      },
    )

    await session.context.close()
  })

  test('05 functions, sites, messaging, api keys', async ({ browser }) => {
    const journey = 'Functions, Sites, Messaging, API keys'
    const projectId = requireState('projectId')
    const session = await openSession(browser)
    const { page } = session
    const failures: string[] = []
    const soft = async (
      id: string,
      title: string,
      body: () => Promise<void>,
    ) => {
      await step(session, journey, id, title, body).catch((error) =>
        failures.push(`${id}: ${error.message}`),
      )
    }

    await soft('40-functions-list', 'Functions page renders', async () => {
      await visit(page, `/projects/${projectId}/functions`)
      await noErrorPage(page)
      await expect(
        page.getByText(/Create function|No functions|Functions/i).first(),
      ).toBeVisible({ timeout: SLOW })
    })

    await soft('41-sites-list', 'Sites page renders', async () => {
      await visit(page, `/projects/${projectId}/sites`)
      await noErrorPage(page)
      await expect(
        page.getByText(/Create site|No sites|Sites/i).first(),
      ).toBeVisible({ timeout: SLOW })
    })

    await soft(
      '42-messaging-topics',
      'Messaging topics page renders',
      async () => {
        await visit(page, `/projects/${projectId}/messaging/topics`)
        await noErrorPage(page)
        await expect(
          page.getByRole('button', { name: 'Create topic' }).first(),
        ).toBeVisible({ timeout: SLOW })
      },
    )

    await soft('43-create-topic', 'Topic created and listed', async () => {
      await page.getByRole('button', { name: 'Create topic' }).first().click()
      const dialog = page.getByRole('dialog')
      await dialog.locator('#topic-name').fill('Newsletter')
      await expectApiCall(page, 'POST', /\/v1\/messaging\/topics\/?$/, () =>
        dialog.getByRole('button', { name: 'Create', exact: true }).click(),
      )
      await visit(page, `/projects/${projectId}/messaging/topics`)
      await expect(page.getByText('Newsletter').first()).toBeVisible({
        timeout: SLOW,
      })
    })

    await soft(
      '44-api-keys',
      'API keys page renders (opened from the sidebar)',
      async () => {
        // A direct load of /api-keys keeps the root loader up (see report); open it the way a user does.
        await visit(page, `/projects/${projectId}/overview`)
        await page.getByRole('link', { name: 'API Keys' }).first().click()
        await page.waitForURL(/\/api-keys/, { timeout: SLOW })
        await settle(page)
        await noErrorPage(page)
        await expect(
          page.getByRole('button', { name: 'Create API key' }).first(),
        ).toBeVisible({ timeout: SLOW })
      },
    )

    await soft('45-create-api-key', 'API key created and listed', async () => {
      await page.getByRole('button', { name: 'Create API key' }).first().click()
      const drawer = page.getByRole('dialog')
      await drawer.locator('#name').fill('candidate-key')
      const selectAll = drawer
        .getByRole('button', { name: /Select all/i })
        .first()
      if (await selectAll.isVisible().catch(() => false))
        await selectAll.click()
      await expectApiCall(page, 'POST', /\/keys\/?$/, () =>
        drawer.getByRole('button', { name: 'Create API key' }).last().click(),
      )
      await page.keyboard.press('Escape')
      await expect(page.getByText('candidate-key').first()).toBeVisible({
        timeout: SLOW,
      })
    })

    await soft(
      '46-api-keys-direct-load',
      'API keys page loads by URL',
      async () => {
        await page.goto(`/projects/${projectId}/api-keys`, {
          waitUntil: 'domcontentloaded',
          timeout: SLOW,
        })
        await expect(page.locator('[data-fullscreen-loader]')).toHaveCount(0, {
          timeout: 90_000,
        })
        await expect(
          page.getByRole('button', { name: 'Create API key' }).first(),
        ).toBeVisible()
      },
    )

    await session.context.close()
    expect(failures, failures.join('\n')).toEqual([])
  })

  test('06 realtime', async ({ browser }) => {
    const journey = 'Realtime'
    const projectId = requireState('projectId')
    const session = await openSession(browser)
    const { page } = session
    type Socket = {
      url: string
      error?: string
      closed: boolean
      received: string[]
      sent: string[]
    }
    const sockets: Socket[] = []
    const workerSocket = (fragment: string) =>
      sockets.find(
        (s) =>
          s.url.startsWith(API_ORIGIN.replace(/^http/, 'ws')) &&
          s.url.includes(fragment),
      )
    page.on('websocket', (socket) => {
      const url = socket
        .url()
        .replace(/([?&](?:token|secret|key)=)[^&]+/gi, '$1***')
      const entry: Socket = { url, closed: false, received: [], sent: [] }
      sockets.push(entry)
      socket.on('framereceived', (frame) =>
        entry.received.push(String(frame.payload).slice(0, 300)),
      )
      socket.on('framesent', (frame) =>
        entry.sent.push(String(frame.payload).slice(0, 300)),
      )
      socket.on('socketerror', (error) => (entry.error = String(error)))
      socket.on('close', () => (entry.closed = true))
    })

    await step(
      session,
      journey,
      '50-console-realtime',
      'Console realtime channel subscribed on the Worker socket',
      async () => {
        await visit(page, `/projects/${projectId}/realtime`)
        await noErrorPage(page)
        // /realtime opens the Playground; the Console's own socket subscribes to `console`.
        await expect(
          page.getByRole('heading', { name: 'Playground' }),
        ).toBeVisible({ timeout: SLOW })
        await expect
          .poll(
            () =>
              workerSocket('project=console')?.received.some((f) =>
                f.includes('"to":"subscribe","success":true'),
              ),
            {
              timeout: 60_000,
            },
          )
          .toBe(true)
      },
    )

    await step(
      session,
      journey,
      '51-realtime-playground',
      'Realtime playground shows the project socket URL',
      async () => {
        await page.getByRole('radio', { name: 'Realtime' }).click()
        const status = page.getByRole('status', { name: /Connection status/ })
        await expect(status).toBeVisible()
        await expect(status).toContainText(`/v1/realtime?project=${projectId}`)
      },
    )

    await step(
      session,
      journey,
      '52-realtime-connect',
      'Playground connects to the project realtime socket',
      async () => {
        await page
          .getByRole('main')
          .getByRole('button', { name: 'Connect', exact: true })
          .click()
        await expect
          .poll(
            () =>
              workerSocket(`project=${projectId}`)?.received.some((f) =>
                f.includes('"type":"connected"'),
              ),
            {
              timeout: 60_000,
            },
          )
          .toBe(true)
        const socket = workerSocket(`project=${projectId}`)!
        expect(socket.error, JSON.stringify(socket)).toBeUndefined()
        await expect(
          page.getByRole('status', { name: /Connection status: Connected/ }),
        ).toBeVisible()
      },
    )

    fs.writeFileSync(
      path.join(SHOTS, 'websockets.json'),
      JSON.stringify(sockets, null, 2),
    )
    await session.context.close()
  })
})
