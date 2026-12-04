import { devices, type PlaywrightTestConfig } from '@playwright/test'
import { E2E_VIEWPORT } from './e2e/config/viewport'

/**
 * Production-screens lane: drives the deployed Console (Cloudflare workers.dev)
 * against the deployed API Worker and saves a screenshot per step.
 *
 * Read-only by design: the console accepts one root account and the owner must
 * own it, so the spec never signs up or signs in successfully. See
 * e2e/production-screens.spec.ts for the journeys and the command.
 *
 * Env:
 *   PRODUCTION_CONSOLE_URL  Console origin (default https://fullboard-console.mbza.workers.dev)
 *   PRODUCTION_API_URL      API endpoint, `/v1` included (default https://fullboard.mbza.workers.dev/v1)
 *   PRODUCTION_SHOTS_DIR    screenshot + report directory (default /tmp/opencode/prod-console-shots)
 *   PRODUCTION_CHROMIUM     optional Chromium executable (when the pinned build is not installed)
 */
const consoleUrl =
  process.env.PRODUCTION_CONSOLE_URL ||
  'https://fullboard-console.mbza.workers.dev'

const config: PlaywrightTestConfig = {
  testDir: 'e2e',
  testMatch: /production-screens\.spec\.ts/,
  outputDir: `${process.env.PRODUCTION_SHOTS_DIR || '/tmp/opencode/prod-console-shots'}/test-results`,
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 3 * 60_000,
  expect: { timeout: 30_000 },
  reporter: [['list']],
  use: {
    ...devices['Desktop Chrome'],
    baseURL: consoleUrl,
    viewport: E2E_VIEWPORT,
    contextOptions: { screen: E2E_VIEWPORT },
    actionTimeout: 30_000,
    navigationTimeout: 60_000,
    trace: 'retain-on-failure',
    screenshot: 'off',
    launchOptions: {
      // Block third-party cookies as Chrome's phase-out does: the session
      // cookie step must hold without them (Console and API are same-site).
      args: ['--test-third-party-cookie-phaseout'],
      ...(process.env.PRODUCTION_CHROMIUM
        ? { executablePath: process.env.PRODUCTION_CHROMIUM }
        : {}),
    },
  },
}

export default config
