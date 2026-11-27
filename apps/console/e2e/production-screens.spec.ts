/**
 * Production screens: the deployed Console against the deployed API Worker.
 *
 * What it proves: the Console served from Cloudflare static assets loads, is
 * configured for the production endpoint, reaches the API from the browser
 * (CORS with credentials from the Console origin), shows the API's answer to a
 * failed sign-in, renders the sign-up form, and that the browser sends the
 * API's session cookie on Console requests (both hosts are same-site under
 * the `workers.dev` public suffix, so no `X-Fallback-Cookies` is needed).
 *
 * Read-only: the console accepts exactly one root account and the owner must
 * own it. No step signs up or signs in successfully. A route guard aborts any
 * `POST /v1/account` and any session creation other than the invalid
 * credentials below, and fails the run if one is attempted.
 *
 * Command (from apps/console):
 *   PRODUCTION_SHOTS_DIR=/tmp/opencode/prod-console-shots \
 *   node node_modules/.bin/playwright test --config playwright.production.config.ts
 * Writes one PNG per step, steps.jsonl and report.md into the shots directory.
 */
import fs from 'node:fs'
import path from 'node:path'
import type { Browser, BrowserContext, Page, Response } from '@playwright/test'
import { expect, test } from '@playwright/test'
import { E2E_VIEWPORT } from './config/viewport'

const SHOTS =
  process.env.PRODUCTION_SHOTS_DIR || '/tmp/opencode/prod-console-shots'
const CONSOLE = (
  process.env.PRODUCTION_CONSOLE_URL ||
  'https://fullboard-console.mbza.workers.dev'
).replace(/\/$/, '')
const API = (
  process.env.PRODUCTION_API_URL || 'https://fullboard.mbza.workers.dev/v1'
).replace(/\/$/, '')
const API_ORIGIN = new URL(API).origin
const API_HOST = new URL(API).hostname
const STEPS_FILE = path.join(SHOTS, 'steps.jsonl')
// Never a real account: the API answers 401 user_invalid_credentials.
const PROBE_EMAIL = 'production-probe@example.com'
const PROBE_PASSWORD = 'not-a-real-password-0'

type ApiCall = { method: string; path: string; status: number }
type Session = {
  context: BrowserContext
  page: Page
  calls: ApiCall[]
  blocked: string[]
}

fs.mkdirSync(SHOTS, { recursive: true })

async function openSession(browser: Browser): Promise<Session> {
  const context = await browser.newContext({
    baseURL: CONSOLE,
    viewport: E2E_VIEWPORT,
    screen: E2E_VIEWPORT,
  })
  const blocked: string[] = []
  // Guard: no root account, no real session, whatever the UI does.
  await context.route(`${API_ORIGIN}/**`, async (route) => {
    const request = route.request()
    const { pathname } = new URL(request.url())
    const creates =
      request.method() === 'POST' &&
      (/^\/v1\/account\/?$/.test(pathname) ||
        pathname.startsWith('/v1/account/sessions') ||
        pathname.startsWith('/v1/account/tokens'))
    const probe =
      pathname === '/v1/account/sessions/email' &&
      (request.postData() ?? '').includes(PROBE_EMAIL)
    if (creates && !probe) {
      blocked.push(`${request.method()} ${pathname}`)
      await route.abort('blockedbyclient')
      return
    }
    await route.continue()
  })
  const page = await context.newPage()
  const calls: ApiCall[] = []
  page.on('response', (response: Response) => {
    const url = new URL(response.url())
    if (url.origin !== API_ORIGIN) return
    if (response.request().method() === 'OPTIONS') return
    calls.push({
      method: response.request().method(),
      path: url.pathname,
      status: response.status(),
    })
  })
  return { context, page, calls, blocked }
}

async function step(
  session: Session,
  id: string,
  title: string,
  body: (notes: string[]) => Promise<void>,
): Promise<void> {
  const notes: string[] = []
  const callsBefore = session.calls.length
  let error: unknown
  try {
    await body(notes)
    expect(session.blocked, 'account or session creation attempted').toEqual([])
  } catch (caught) {
    error = caught
  }
  const { page } = session
  await page.waitForTimeout(400).catch(() => undefined)
  const screenshot = path.join(SHOTS, `${id}.png`)
  await page
    .screenshot({ path: screenshot, fullPage: false })
    .catch(() => undefined)
  fs.appendFileSync(
    STEPS_FILE,
    JSON.stringify({
      id,
      title,
      status: error ? 'fail' : 'pass',
      url: page.url(),
      screenshot,
      notes,
      apiCalls: session.calls.slice(callsBefore),
      error: error
        ? String((error as Error).message ?? error)
            .split('\n')
            .slice(0, 12)
            .join('\n')
        : undefined,
    }) + '\n',
  )
  if (error) throw error
}

async function settle(page: Page) {
  await expect(page.locator('[data-fullscreen-loader]')).toHaveCount(0, {
    timeout: 60_000,
  })
}

/** fetch() from the Console page itself, so CORS and cookies apply. */
async function fetchFromConsole(page: Page, url: string) {
  return page.evaluate(async (target) => {
    const response = await fetch(target, {
      credentials: 'include',
      headers: { 'X-Appwrite-Project': 'console' },
    })
    return {
      status: response.status,
      body: (await response.text()).slice(0, 600),
      fallback: response.headers.get('X-Fallback-Cookies'),
    }
  }, url)
}

test.describe.configure({ mode: 'serial' })

test.describe('production screens', () => {
  test.beforeAll(() => {
    for (const file of fs.readdirSync(SHOTS)) {
      if (file.endsWith('.png') || file === 'steps.jsonl') {
        fs.rmSync(path.join(SHOTS, file))
      }
    }
  })

  test('API answers health and locale', async ({ browser }) => {
    const session = await openSession(browser)
    const { page } = session
    await step(
      session,
      '01-api-health-version',
      'GET /v1/health/version',
      async (notes) => {
        const response = await page.goto(`${API}/health/version`)
        expect(response?.status()).toBe(200)
        const body = (await response?.json()) as { version?: string }
        expect(body.version).toMatch(/^\d+\.\d+\.\d+/)
        notes.push(`version ${body.version}`)
      },
    )
    await step(session, '02-api-locale', 'GET /v1/locale', async (notes) => {
      const response = await page.goto(`${API}/locale`, {
        referer: CONSOLE,
      })
      expect(response?.status()).toBe(200)
      const body = (await response?.json()) as Record<string, unknown>
      for (const key of ['ip', 'countryCode', 'continentCode', 'eu']) {
        expect(body).toHaveProperty(key)
      }
      notes.push(
        `countryCode ${String(body.countryCode)}, continent ${String(body.continentCode)}`,
      )
    })
    await session.context.close()
  })

  test('guest lands on sign-in and reaches the API', async ({ browser }) => {
    const session = await openSession(browser)
    const { page } = session
    await step(
      session,
      '03-root-redirects-to-sign-in',
      'Guest on / is sent to /sign-in',
      async (notes) => {
        await page.goto('/', { waitUntil: 'domcontentloaded' })
        await page.waitForURL(/\/sign-in/, { timeout: 60_000 })
        await settle(page)
        const config = await page.evaluate(
          () =>
            (window as unknown as { __APP_CONFIG__?: Record<string, string> })
              .__APP_CONFIG__,
        )
        expect(config?.appwriteEndpoint).toBe(API)
        expect(config?.consoleProfile).toBe('self-hosted')
        notes.push(
          `__APP_CONFIG__ endpoint ${config?.appwriteEndpoint}, profile ${config?.consoleProfile}`,
        )
      },
    )
    await step(
      session,
      '04-sign-in-page',
      'Sign-in page rendered, API reachable from the Console origin',
      async (notes) => {
        await expect(
          page.getByRole('heading', { name: 'Welcome back' }),
        ).toBeVisible()
        await expect(page.locator('input[name="email"]')).toBeEditable()
        await expect(page.locator('input[name="password"]')).toBeEditable()
        await expect(
          page.getByRole('button', { name: 'Login', exact: true }),
        ).toBeVisible()
        const locale = await fetchFromConsole(page, `${API}/locale`)
        expect(locale.status).toBe(200)
        expect(JSON.parse(locale.body)).toHaveProperty('countryCode')
        const account = await fetchFromConsole(page, `${API}/account`)
        expect(account.status).toBe(401)
        expect(JSON.parse(account.body).type).toBe('general_unauthorized_scope')
        notes.push(
          `browser fetch /v1/locale -> ${locale.status}; /v1/account -> ${account.status} general_unauthorized_scope`,
        )
      },
    )
    await step(
      session,
      '05-sign-in-invalid-credentials',
      'Invalid credentials are refused by the API and shown',
      async (notes) => {
        await page.locator('input[name="email"]').fill(PROBE_EMAIL)
        await page.locator('input[name="password"]').fill(PROBE_PASSWORD)
        const answer = page.waitForResponse(
          (response) =>
            response.url() === `${API}/account/sessions/email` &&
            response.request().method() === 'POST',
        )
        await page.getByRole('button', { name: 'Login', exact: true }).click()
        const response = await answer
        expect(response.status()).toBe(401)
        const body = (await response.json()) as {
          type: string
          message: string
        }
        expect(body.type).toBe('user_invalid_credentials')
        await expect(page.getByText(body.message).first()).toBeVisible()
        notes.push(
          `POST /v1/account/sessions/email -> 401 ${body.type}, message shown`,
        )
      },
    )
    await session.context.close()
  })

  test('sign-up form renders (not submitted)', async ({ browser }) => {
    const session = await openSession(browser)
    const { page } = session
    await step(
      session,
      '06-sign-up-form',
      'Sign-up form rendered, left empty and not submitted',
      async (notes) => {
        await page.goto('/sign-up', { waitUntil: 'domcontentloaded' })
        await settle(page)
        await expect(
          page.getByRole('heading', { name: 'Create an account' }),
        ).toBeVisible()
        for (const name of ['name', 'email', 'password']) {
          await expect(page.locator(`input[name="${name}"]`)).toBeEditable()
        }
        await expect(
          page.getByRole('button', { name: 'Sign up', exact: true }),
        ).toBeVisible()
        notes.push(
          'name, email and password fields editable; Sign up not clicked',
        )
      },
    )
    await session.context.close()
  })

  test('browser sends the API session cookie from the Console', async ({
    browser,
  }) => {
    const session = await openSession(browser)
    const { page, context } = session
    await step(
      session,
      '07-session-cookie-same-site',
      'API cookie is sent on Console requests (same-site)',
      async (notes) => {
        await page.goto('/sign-in', { waitUntil: 'domcontentloaded' })
        await settle(page)
        // The shape the API sets (session.rs append_cookie_pair); an unknown value.
        await context.addCookies([
          {
            name: 'a_session_console',
            value: 'production-probe-not-a-session',
            domain: `.${API_HOST}`,
            path: '/',
            secure: true,
            httpOnly: true,
            sameSite: 'None',
            expires: Math.floor(Date.now() / 1000) + 600,
          },
        ])
        const sent = page.waitForRequest(
          (request) =>
            request.url() === `${API}/account` && request.method() === 'GET',
        )
        const account = await fetchFromConsole(page, `${API}/account`)
        const cookie = (await (await sent).allHeaders())['cookie'] ?? ''
        expect(cookie).toContain('a_session_console=')
        expect(account.status).toBe(401)
        expect(account.fallback).toBeNull()
        notes.push(
          `Cookie header sent to ${API_HOST} from ${new URL(CONSOLE).host}; /v1/account -> ${account.status} (unknown session), no X-Fallback-Cookies`,
        )
      },
    )
    await session.context.close()
  })

  test.afterAll(() => {
    const steps = fs.existsSync(STEPS_FILE)
      ? fs
          .readFileSync(STEPS_FILE, 'utf8')
          .split('\n')
          .filter(Boolean)
          .map((line) => JSON.parse(line))
      : []
    const passed = steps.filter((s) => s.status === 'pass').length
    const lines = [
      '# Console production screens',
      '',
      `Generated ${new Date().toISOString()}: Console ${CONSOLE}, API ${API}.`,
      `Steps: ${passed} passed, ${steps.length - passed} failed.`,
      '',
      'Read-only run against the deployed Workers: no account was created and no session',
      'was opened (a route guard aborts sign-up and session creation). Candidate evidence',
      'on production, not a parity claim.',
      '',
      '| Step | Result | Screenshot | Evidence |',
      '|---|---|---|---|',
      ...steps.map(
        (s) =>
          `| ${s.id}: ${s.title} | ${s.status === 'pass' ? 'pass' : 'FAIL'} | [${path.basename(s.screenshot)}](${path.basename(s.screenshot)}) | ${[
            ...s.notes,
            s.error ? `error: ${s.error.split('\n')[0]}` : '',
          ]
            .filter(Boolean)
            .join('; ')
            .replace(/\|/g, '\\|')} |`,
      ),
      '',
      '## API calls made by the Console',
      '',
      ...steps.flatMap((s) =>
        s.apiCalls.length
          ? [
              `- ${s.id}: ${s.apiCalls.map((c: ApiCall) => `${c.method} ${c.path} ${c.status}`).join(', ')}`,
            ]
          : [],
      ),
      '',
    ]
    fs.writeFileSync(path.join(SHOTS, 'report.md'), lines.join('\n'))
  })
})
