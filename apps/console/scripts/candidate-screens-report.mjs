#!/usr/bin/env node
// Usage: node apps/console/scripts/candidate-screens-report.mjs <shots dir> [playwright exit status]
//
// Turns `<shots>/steps.jsonl` (written by e2e/candidate-screens.spec.ts) into
// `<shots>/report.md`: one row per step with its screenshot, and for each
// failed step the assertion message and the failing Worker calls
// (method, path, status, response body).
import fs from 'node:fs'
import path from 'node:path'

const [shots, exitStatus = '?'] = process.argv.slice(2)
if (!shots) {
  console.error(
    'Usage: candidate-screens-report.mjs <shots dir> [playwright exit status]',
  )
  process.exit(2)
}

const stepsFile = path.join(shots, 'steps.jsonl')
const steps = fs.existsSync(stepsFile)
  ? fs
      .readFileSync(stepsFile, 'utf8')
      .split('\n')
      .filter(Boolean)
      .map((line) => JSON.parse(line))
  : []

const journeys = new Map()
for (const entry of steps) {
  if (!journeys.has(entry.journey)) journeys.set(entry.journey, [])
  journeys.get(entry.journey).push(entry)
}

const fence = (text) =>
  '```text\n' + String(text).replace(/```/g, "'''") + '\n```'
const lines = []
const passed = steps.filter((s) => s.status === 'pass').length
lines.push('# Console candidate screens')
lines.push('')
lines.push(`Generated ${new Date().toISOString()} from \`${stepsFile}\`.`)
lines.push(
  `Playwright exit status: ${exitStatus}. Steps: ${passed} passed, ${steps.length - passed} failed.`,
)
lines.push('')
lines.push(
  'Candidate-only evidence: the Console ran against the local Worker (`wrangler dev --local`);',
)
lines.push(
  'no reference endpoint was compared, so nothing here is a parity claim.',
)
lines.push('')
lines.push('## Journeys')
lines.push('')
lines.push('| Journey | Result | Steps |')
lines.push('|---|---|---|')
for (const [journey, entries] of journeys) {
  const failed = entries.filter((e) => e.status !== 'pass')
  lines.push(
    `| ${journey} | ${failed.length ? 'FAIL' : 'pass'} | ${entries.length - failed.length}/${entries.length} |`,
  )
}
lines.push('')
lines.push('## Steps')
lines.push('')
lines.push('| Step | Result | What is asserted | Screenshot |')
lines.push('|---|---|---|---|')
for (const entry of steps) {
  lines.push(
    `| ${entry.id} | ${entry.status} | ${entry.title} | \`${entry.screenshot}\` |`,
  )
}

const failures = steps.filter((s) => s.status !== 'pass')
if (failures.length) {
  lines.push('')
  lines.push('## Failures')
  for (const entry of failures) {
    lines.push('')
    lines.push(`### ${entry.id}: ${entry.title}`)
    lines.push('')
    lines.push(`- Page: \`${entry.url}\``)
    lines.push(`- Screenshot: \`${entry.screenshot}\``)
    lines.push('')
    lines.push(fence(entry.error ?? ''))
    if (entry.failedCalls?.length) {
      lines.push('')
      lines.push('Failing Worker calls during this step:')
      lines.push('')
      for (const call of entry.failedCalls) {
        lines.push(`- \`${call.method} ${call.path}\` -> **${call.status}**`)
        if (call.requestBody)
          lines.push('', 'Request body:', '', fence(call.requestBody))
        if (call.body) lines.push('', 'Response:', '', fence(call.body), '')
      }
    } else {
      lines.push('')
      lines.push(
        'No Worker call failed during this step (UI or assertion failure).',
      )
    }
  }
}

const nonFatal = steps.flatMap((s) =>
  s.status === 'pass'
    ? (s.failedCalls ?? []).map((call) => ({ step: s.id, ...call }))
    : [],
)
if (nonFatal.length) {
  lines.push('')
  lines.push('## Non-fatal 4xx/5xx during passing steps')
  lines.push('')
  lines.push(
    'The Console tolerated these answers; they did not break the step.',
  )
  lines.push('')
  lines.push('| Step | Call | Status | Body (truncated) |')
  lines.push('|---|---|---|---|')
  for (const call of nonFatal) {
    const body = (call.body ?? '')
      .replace(/\s+/g, ' ')
      .replace(/\|/g, '\\|')
      .slice(0, 200)
    lines.push(
      `| ${call.step} | \`${call.method} ${call.path.replace(/\|/g, '\\|')}\` | ${call.status} | ${body} |`,
    )
  }
}

fs.writeFileSync(path.join(shots, 'report.md'), lines.join('\n') + '\n')
console.log(
  `report: ${path.join(shots, 'report.md')} (${passed}/${steps.length} steps passed)`,
)
