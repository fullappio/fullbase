import { devices, type PlaywrightTestConfig } from '@playwright/test'
import { E2E_VIEWPORT } from './e2e/config/viewport'

/**
 * Candidate-screens lane: drives the Console against the local Rust Worker
 * (`wrangler dev --local`) and saves a screenshot per journey step.
 *
 * No `webServer` and no `setup` project: `scripts/candidate-screens.sh` starts
 * the Worker and the Console dev server, and the spec signs up its own account.
 * Nothing is mocked; every API call reaches the Worker.
 *
 * Env:
 *   CANDIDATE_CONSOLE_URL  Console origin (default http://localhost:18901)
 *   CANDIDATE_API_URL      Worker endpoint, `/v1` included (default http://localhost:18900/v1)
 *   CANDIDATE_SHOTS_DIR    screenshot + log directory (default /tmp/opencode/console-shots)
 *   CANDIDATE_CHROMIUM     optional Chromium executable (when the pinned build is not installed)
 */
const consoleUrl = process.env.CANDIDATE_CONSOLE_URL || 'http://localhost:18901'

const config: PlaywrightTestConfig = {
  testDir: 'e2e',
  testMatch: /candidate-screens\.spec\.ts/,
  outputDir: process.env.CANDIDATE_SHOTS_DIR
    ? `${process.env.CANDIDATE_SHOTS_DIR}/test-results`
    : 'test-results/candidate-screens',
  // Journeys run in file order in one worker; a failed journey does not skip the next.
  fullyParallel: false,
  workers: 1,
  retries: 0,
  // The Vite dev server compiles each route on first visit.
  timeout: 15 * 60_000,
  expect: { timeout: 30_000 },
  reporter: [['list']],
  use: {
    ...devices['Desktop Chrome'],
    baseURL: consoleUrl,
    viewport: E2E_VIEWPORT,
    contextOptions: { screen: E2E_VIEWPORT },
    actionTimeout: 30_000,
    navigationTimeout: 240_000,
    trace: 'retain-on-failure',
    screenshot: 'off',
    // Optional: a Chromium already on disk when the pinned Playwright build is not installed.
    launchOptions: process.env.CANDIDATE_CHROMIUM
      ? { executablePath: process.env.CANDIDATE_CHROMIUM }
      : {},
  },
}

export default config
