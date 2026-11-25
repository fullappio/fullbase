/**
 * Static duplicate-key check for the Console dictionaries.
 *
 * Every `src/lib/i18n/dictionaries/<lang>/*.ts` file contributes to one merged
 * map, so a key defined twice silently renders whichever file the language
 * index spreads last. This script fails when:
 *
 * - one file defines the same key twice (the object literal keeps the last one),
 * - two files of the same language define the same key with different values.
 *
 * Same-value duplicates across files are reported as warnings; `--strict` turns
 * them into failures as well. The dictionaries currently contain none.
 *
 * Usage:
 *   bun run scripts/i18n-check-dictionaries.ts
 *   bun run scripts/i18n-check-dictionaries.ts --strict
 *   node scripts/i18n-check-dictionaries.ts
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

const LANGUAGES = ['he', 'ja'] as const
const DICTIONARIES = join(import.meta.dirname, '../src/lib/i18n/dictionaries')
const strict = process.argv.includes('--strict')

type Entry = { key: string; value: string; line: number }
type Hit = Entry & { file: string }

function countNewlines(source: string, from: number, to: number): number {
  let count = 0
  for (let i = from; i < to; i += 1) {
    if (source.charCodeAt(i) === 10) count += 1
  }
  return count
}

function parseDictionary(source: string, file: string): Entry[] {
  const marker = '= {'
  const markerIndex = source.indexOf(marker)
  if (markerIndex === -1) {
    throw new Error(`${file}: expected "export const … = {"`)
  }

  let i = markerIndex + marker.length
  let line = 1 + countNewlines(source, 0, i)
  const entries: Entry[] = []

  const fail = (message: string): never => {
    throw new Error(`${file}:${line}: ${message}`)
  }

  const skipTrivia = () => {
    while (i < source.length) {
      const char = source[i]
      if (char === '\n') {
        line += 1
        i += 1
      } else if (char === ' ' || char === '\t' || char === '\r') {
        i += 1
      } else if (char === '/' && source[i + 1] === '/') {
        while (i < source.length && source[i] !== '\n') i += 1
      } else if (char === '/' && source[i + 1] === '*') {
        const end = source.indexOf('*/', i + 2)
        if (end === -1) fail('unterminated block comment')
        line += countNewlines(source, i, end)
        i = end + 2
      } else {
        break
      }
    }
  }

  const readString = (): string => {
    const quote = source[i]
    if (quote !== "'" && quote !== '"') fail('expected a quoted string')
    i += 1
    let value = ''
    while (i < source.length) {
      const char = source[i]
      if (char === '\\') {
        const next = source[i + 1]
        if (next === 'n') value += '\n'
        else if (next === 't') value += '\t'
        else if (next === 'r') value += '\r'
        else if (next === 'u') {
          value += String.fromCharCode(Number.parseInt(source.slice(i + 2, i + 6), 16))
          i += 6
          continue
        } else {
          value += next
        }
        i += 2
      } else if (char === quote) {
        i += 1
        return value
      } else if (char === '\n') {
        fail('unterminated string')
      } else {
        value += char
        i += 1
      }
    }
    return fail('unterminated string')
  }

  const readIdentifier = (): string => {
    const start = i
    while (i < source.length && /[A-Za-z0-9_$]/.test(source[i])) i += 1
    if (start === i) fail(`unexpected character ${JSON.stringify(source[i])}`)
    return source.slice(start, i)
  }

  while (i < source.length) {
    skipTrivia()
    if (source[i] === '}') break
    if (i >= source.length) fail('unexpected end of file')

    const startLine = line
    const key = source[i] === "'" || source[i] === '"' ? readString() : readIdentifier()

    skipTrivia()
    if (source[i] !== ':') fail(`expected ":" after ${JSON.stringify(key)}`)
    i += 1
    skipTrivia()
    if (source[i] !== "'" && source[i] !== '"') {
      fail(`expected a string value for ${JSON.stringify(key)}`)
    }
    const value = readString()

    skipTrivia()
    if (source[i] === ',') i += 1
    else if (source[i] !== '}') fail(`expected "," after ${JSON.stringify(key)}`)

    entries.push({ key, value, line: startLine })
  }

  return entries
}

export type DictionaryCheckOptions = {
  strict?: boolean
  quiet?: boolean
  /** Receives one summary line per language. */
  log?: (line: string) => void
  /** Receives error lines. */
  error?: (line: string) => void
  /** Receives warning lines. */
  warn?: (line: string) => void
}

export type DictionaryLanguageCounts = {
  language: string
  files: number
  entries: number
  duplicateKeys: number
  conflictingKeys: number
}

export type DictionaryCheckResult = {
  languages: DictionaryLanguageCounts[]
  errors: number
  warnings: number
  strict: boolean
  ok: boolean
}

/**
 * Parse every dictionary file per language and report duplicate keys and
 * conflicting values. Importable by the unified Console checker; running the
 * module directly keeps the command-line behaviour.
 */
export function checkDictionaries(
  options: DictionaryCheckOptions = {},
): DictionaryCheckResult {
  const strict = options.strict ?? false
  const quiet = options.quiet ?? false
  const log = options.log ?? ((line: string) => console.log(line))
  const error = options.error ?? ((line: string) => console.error(line))
  const warn = options.warn ?? ((line: string) => console.warn(line))

  let errors = 0
  let warnings = 0
  const languages: DictionaryLanguageCounts[] = []

  for (const language of LANGUAGES) {
    const directory = join(DICTIONARIES, language)
    const files = readdirSync(directory)
      .filter((file) => file.endsWith('.ts') && file !== 'index.ts')
      .sort()

    const byKey = new Map<string, Hit[]>()
    let keyCount = 0

    for (const file of files) {
      const entries = parseDictionary(
        readFileSync(join(directory, file), 'utf8'),
        `${language}/${file}`,
      )
      const seen = new Set<string>()

      for (const entry of entries) {
        keyCount += 1
        if (seen.has(entry.key)) {
          errors += 1
          error(
            `error  ${language}/${file}:${entry.line}  duplicate key in one file: ${JSON.stringify(entry.key)}`,
          )
        }
        seen.add(entry.key)

        // Empty values are allowed: fragments such as `prompt` intentionally
        // render nothing when a sentence is assembled around a provider name.
        const hits = byKey.get(entry.key)
        if (hits) hits.push({ ...entry, file })
        else byKey.set(entry.key, [{ ...entry, file }])
      }
    }

    let duplicates = 0
    let conflicts = 0

    for (const [key, hits] of byKey) {
      if (hits.length < 2) continue
      duplicates += 1
      const values = new Set(hits.map((hit) => hit.value))
      const places = hits.map((hit) => `${hit.file}:${hit.line}`).join(', ')

      if (values.size > 1) {
        conflicts += 1
        errors += 1
        error(`error  ${language}  conflicting duplicate: ${JSON.stringify(key)}`)
        for (const hit of hits) {
          error(`         ${hit.file}:${hit.line}  ${JSON.stringify(hit.value)}`)
        }
      } else {
        warnings += 1
        if (strict) errors += 1
        const emit = strict ? error : warn
        emit(
          `warn   ${language}  duplicate key with identical value: ${JSON.stringify(key)} (${places})`,
        )
      }
    }

    languages.push({
      language,
      files: files.length,
      entries: keyCount,
      duplicateKeys: duplicates,
      conflictingKeys: conflicts,
    })

    if (!quiet) {
      log(
        `${language}: ${files.length} files, ${keyCount} entries, ${duplicates} duplicate keys, ${conflicts} conflicting`,
      )
    }
  }

  return { languages, errors, warnings, strict, ok: errors === 0 }
}

function main() {
  const result = checkDictionaries({ strict })

  if (!result.ok) {
    console.error(
      `\ni18n dictionary check failed: ${result.errors} error(s), ${result.warnings} warning(s).`,
    )
    process.exit(1)
  }

  console.log(
    `\ni18n dictionary check passed (${result.warnings} warning(s)${result.strict ? ', strict' : ''}).`,
  )
}

if (import.meta.main) main()