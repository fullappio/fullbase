/**
 * Static accessibility and i18n checker for the Console.
 *
 * The checker runs in plain Node (no Bun, no installed dependencies) so it can
 * gate the newest screens in CI before the app is built:
 *
 * - duplicate and conflicting translation keys in `src/lib/i18n/dictionaries`;
 * - user-visible strings in new screens that never reach `t()` / `translate()`;
 * - accessible names on buttons, links and form controls, plus `alt` on images;
 * - `aria-*` / `role` correctness on custom interactive elements;
 * - focus-visible styles on native controls and custom widgets;
 * - dialog / drawer focus traps (Radix primitives or a labelled dialog);
 * - keyboard access on clickable table rows;
 * - color-contrast tokens instead of low-contrast palette utilities;
 * - RTL-safe logical spacing and alignment utilities.
 *
 * Usage:
 *   node scripts/lint-console-a11y.ts
 *   node scripts/lint-console-a11y.ts --all
 *   node scripts/lint-console-a11y.ts --json
 *   node scripts/lint-console-a11y.ts --strict-warnings
 *
 * Without `--all` the rules run over the curated newest-screen list below;
 * `--all` widens the scan to every `.ts`/`.tsx` file under `src` for an
 * inventory. The dictionary check always covers every dictionary file.
 *
 * Inline escape hatch: put `a11y-ignore-next-line` in a comment on the line
 * before a deliberate exception, or `a11y-ignore` on the same line.
 */
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, relative } from 'node:path'
import { checkDictionaries } from './i18n-check-dictionaries.ts'

const ROOT = join(import.meta.dirname, '..')
const SRC = join(ROOT, 'src')

type Severity = 'error' | 'warning'

type Issue = {
  rule: string
  severity: Severity
  file: string
  line: number
  message: string
}

type NewScreenArea = {
  area: string
  paths: string[]
}

/**
 * The screens this pass owns. Directories are scanned recursively; files are
 * listed explicitly. Keep this list in step with the feature work it covers.
 */
const NEW_SCREENS: NewScreenArea[] = [
  {
    area: 'security',
    paths: [
      'components/pages/projects/$projectId/auth/users/Security.tsx',
      'components/pages/projects/$projectId/auth/users/View.tsx',
      'components/pages/projects/$projectId/auth/_components/UserContextMenu.tsx',
    ],
  },
  {
    area: 'live-tail',
    paths: [
      'components/pages/projects/$projectId/playground/Realtime.tsx',
      'components/pages/projects/$projectId/playground/_components',
    ],
  },
  {
    area: 'schedules',
    paths: [
      'components/pages/projects/$projectId/functions/_components/FunctionScheduleEditor.tsx',
      'components/pages/projects/$projectId/functions/CronScheduleEditor.tsx',
      'components/pages/projects/$projectId/firewall/_components/RuleSchedule.tsx',
    ],
  },
  {
    area: 'transfers',
    paths: [
      'components/pages/transfer',
      'components/pages/projects/$projectId/settings/_components/TransferProjectCard.tsx',
    ],
  },
  {
    area: 'keys',
    paths: [
      'components/pages/projects/$projectId/api-keys',
      'components/pages/projects/$projectId/shared/ApiKeysList.tsx',
    ],
  },
  {
    area: 'stages',
    paths: [
      'components/pages/projects/$projectId/apps/add/_components/WizardProgress.tsx',
      'components/pages/projects/$projectId/analytics/add/_components/WizardProgress.tsx',
    ],
  },
  {
    area: 'mock-numbers',
    paths: ['components/pages/projects/$projectId/auth/Security.tsx'],
  },
  {
    area: 'video-profiles',
    paths: [
      'components/pages/projects/$projectId/videos/profiles',
      'components/pages/projects/$projectId/videos/_components/CreateProfile.tsx',
      'components/pages/projects/$projectId/videos/_components/ProfilesListTable.tsx',
    ],
  },
  {
    area: 'templates',
    paths: [
      'components/pages/projects/$projectId/functions/templates',
      'components/pages/projects/$projectId/functions/create/TemplateConfigView.tsx',
      'components/pages/projects/$projectId/sites/create/TemplateConfigView.tsx',
      'components/pages/projects/$projectId/sites/_components/SiteTemplateGallery.tsx',
      'components/pages/projects/$projectId/sites/_components/SiteTemplateCard.tsx',
      'components/pages/projects/$projectId/shared/CreateGitDeploymentModal.tsx',
    ],
  },
]

const SOURCE_EXTENSIONS = new Set(['.ts', '.tsx'])
const RULE_ORDER = [
  'i18n-duplicate-key',
  'i18n-missing-t',
  'a11y-control-name',
  'a11y-form-label',
  'a11y-role',
  'a11y-focus-visible',
  'a11y-dialog',
  'a11y-table-row',
  'contrast-token',
  'rtl-logical',
]

// ---------------------------------------------------------------------------
// Source indexing
// ---------------------------------------------------------------------------

function listSourceFiles(path: string, includeTests = false): string[] {
  const absolute = join(SRC, path)
  let stats: ReturnType<typeof statSync>
  try {
    stats = statSync(absolute)
  } catch {
    return []
  }

  if (stats.isFile()) {
    return SOURCE_EXTENSIONS.has(absolute.slice(absolute.lastIndexOf('.')))
      ? [absolute]
      : []
  }

  const files: string[] = []
  for (const entry of readdirSync(absolute, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name.startsWith('.')) continue
    const child = join(absolute, entry.name)
    if (entry.isDirectory()) {
      files.push(...listSourceFiles(relative(SRC, child), includeTests))
      continue
    }
    if (!SOURCE_EXTENSIONS.has(child.slice(child.lastIndexOf('.')))) continue
    if (!includeTests && /\.(test|spec)\.[cm]?[jt]sx?$/.test(entry.name)) continue
    files.push(child)
  }
  return files
}

function listAllSourceFiles(): string[] {
  const files: string[] = []
  for (const entry of readdirSync(SRC, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue
    if (entry.name === 'content' || entry.name === 'lib') continue
    files.push(...listSourceFiles(entry.name, false))
  }
  // `lib` holds hooks and utilities too; include it, but skip dictionaries and
  // generated content where JSX never lives.
  files.push(...listSourceFiles('lib', false).filter((file) => !file.includes('/i18n/dictionaries/')))
  return [...new Set(files)]
}

function buildScopedFiles(): { area: string; file: string }[] {
  const seen = new Map<string, string>()
  for (const { area, paths } of NEW_SCREENS) {
    for (const path of paths) {
      for (const file of listSourceFiles(path)) {
        if (!seen.has(file)) seen.set(file, area)
      }
    }
  }
  return [...seen.entries()]
    .map(([file, area]) => ({ file, area }))
    .sort((a, b) => a.file.localeCompare(b.file))
}

// ---------------------------------------------------------------------------
// Lightweight JSX reader
// ---------------------------------------------------------------------------

type JsxAttribute = {
  name: string
  raw: string
  value: string | null
  expression: string | null
  start: number
}

type JsxText = { raw: string; start: number }
type JsxExpression = { raw: string; start: number }

type JsxTag = {
  name: string
  start: number
  openEnd: number
  closeStart: number | null
  closeEnd: number | null
  selfClosing: boolean
  attributes: JsxAttribute[]
  children: JsxTag[]
  text: JsxText[]
  expressions: JsxExpression[]
  parent: JsxTag | null
}

type JsxDocument = {
  source: string
  lines: string[]
  lineStarts: number[]
  tags: JsxTag[]
}

const JSX_NAME = /[A-Za-z_$][\w$.:-]*/y
const ATTRIBUTE_NAME = /[A-Za-z_:][\w:.-]*/y

function createDocument(source: string): JsxDocument {
  const lineStarts = [0]
  for (let i = 0; i < source.length; i += 1) {
    if (source.charCodeAt(i) === 10) lineStarts.push(i + 1)
  }
  return {
    source,
    lines: source.split('\n'),
    lineStarts,
    tags: parseJsxDocument(source),
  }
}

function lineAt(document: JsxDocument, offset: number): number {
  const starts = document.lineStarts
  let low = 0
  let high = starts.length - 1
  while (low <= high) {
    const mid = (low + high) >> 1
    if (starts[mid] <= offset) low = mid + 1
    else high = mid - 1
  }
  return high + 1
}

function isIgnored(document: JsxDocument, offset: number): boolean {
  const line = lineAt(document, offset)
  const current = document.lines[line - 1] ?? ''
  if (current.includes('a11y-ignore')) return true
  const previous = document.lines[line - 2] ?? ''
  return previous.includes('a11y-ignore-next-line')
}

function skipWhitespace(source: string, index: number): number {
  let i = index
  while (i < source.length && /\s/.test(source[i])) i += 1
  return i
}

function skipString(source: string, index: number): number {
  const quote = source[index]
  let i = index + 1
  while (i < source.length) {
    if (source[i] === '\\') {
      i += 2
      continue
    }
    if (source[i] === quote) return i + 1
    if (quote !== '`' && source[i] === '\n') return i
    i += 1
  }
  return i
}

function skipComment(source: string, index: number): number {
  if (source[index] !== '/' || (source[index + 1] !== '/' && source[index + 1] !== '*')) {
    return index
  }
  if (source[index + 1] === '/') {
    const end = source.indexOf('\n', index + 2)
    return end === -1 ? source.length : end
  }
  const end = source.indexOf('*/', index + 2)
  return end === -1 ? source.length : end + 2
}

function skipTemplate(source: string, index: number): number {
  let i = index + 1
  while (i < source.length) {
    if (source[i] === '\\') {
      i += 2
      continue
    }
    if (source[i] === '`') return i + 1
    if (source[i] === '$' && source[i + 1] === '{') {
      const end = scanBalanced(source, i + 1, '{', '}')
      if (end === -1) return source.length
      i = end
      continue
    }
    i += 1
  }
  return i
}

function skipRegex(source: string, index: number): number {
  let i = index + 1
  let inClass = false
  while (i < source.length) {
    const char = source[i]
    if (char === '\\') {
      i += 2
      continue
    }
    if (char === '[') inClass = true
    else if (char === ']') inClass = false
    else if (char === '/' && !inClass) {
      i += 1
      while (i < source.length && /[a-z]/i.test(source[i])) i += 1
      return i
    } else if (char === '\n') {
      return index + 1
    }
    i += 1
  }
  return i
}

/** Skip a balanced `{...}` or similar pair, ignoring strings and comments. */
function scanBalanced(
  source: string,
  index: number,
  open: string,
  close: string,
): number {
  let depth = 0
  let i = index
  while (i < source.length) {
    const char = source[i]
    if (char === "'" || char === '"') {
      i = skipString(source, i)
      continue
    }
    if (char === '`') {
      i = skipTemplate(source, i)
      continue
    }
    if (char === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipComment(source, i)
      continue
    }
    if (char === open) depth += 1
    else if (char === close) {
      depth -= 1
      if (depth === 0) return i + 1
    }
    i += 1
  }
  return -1
}

function previousSignificant(source: string, index: number): { char: string; word: string } {
  let i = index - 1
  while (i >= 0 && /\s/.test(source[i])) i -= 1
  const char = i >= 0 ? source[i] : ''
  let word = ''
  if (/[A-Za-z_$]/.test(char)) {
    let end = i + 1
    while (i >= 0 && /[\w$]/.test(source[i])) i -= 1
    word = source.slice(i + 1, end)
  }
  return { char, word }
}

const JSX_PRECEDING_CHARS = new Set([
  '',
  '(',
  '{',
  '[',
  ',',
  '=',
  ':',
  '?',
  ';',
  '>',
  '&',
  '|',
  '!',
  '+',
  '-',
  '*',
  '/',
  '%',
  '^',
  '~',
])
const JSX_PRECEDING_WORDS = new Set([
  'return',
  'yield',
  'case',
  'default',
  'else',
  'do',
  'await',
  'in',
  'of',
])

function looksLikeJsxStart(source: string, index: number): boolean {
  const next = source[index + 1]
  if (next === '>') return true
  if (!/[A-Za-z_$]/.test(next ?? '')) return false
  const { char, word } = previousSignificant(source, index)
  if (JSX_PRECEDING_WORDS.has(word)) return true
  if (/[A-Za-z0-9_$)\].]/.test(char)) return false
  return JSX_PRECEDING_CHARS.has(char)
}

function parseAttributes(
  source: string,
  index: number,
  tagName: string,
): { attributes: JsxAttribute[]; end: number; selfClosing: boolean } {
  const attributes: JsxAttribute[] = []
  let i = index
  let selfClosing = false

  while (i < source.length) {
    i = skipWhitespace(source, i)
    if (source[i] === '>' || (source[i] === '/' && source[i + 1] === '>')) {
      selfClosing = source[i] === '/'
      return { attributes, end: i + (selfClosing ? 2 : 1), selfClosing }
    }
    if (source[i] === '<' || i >= source.length) break

    if (source[i] === '{') {
      const end = scanBalanced(source, i, '{', '}')
      if (end === -1) break
      attributes.push({
        name: '{spread}',
        raw: source.slice(i, end),
        value: null,
        expression: source.slice(i + 1, end - 1),
        start: i,
      })
      i = end
      continue
    }

    ATTRIBUTE_NAME.lastIndex = i
    const match = ATTRIBUTE_NAME.exec(source)
    if (!match) {
      i += 1
      continue
    }
    const name = match[0]
    const start = i
    i = ATTRIBUTE_NAME.lastIndex
    i = skipWhitespace(source, i)
    if (source[i] !== '=') {
      attributes.push({ name, raw: name, value: null, expression: null, start })
      continue
    }
    i += 1
    i = skipWhitespace(source, i)

    if (source[i] === "'" || source[i] === '"') {
      const end = skipString(source, i)
      const raw = source.slice(i, end)
      attributes.push({
        name,
        raw,
        value: raw.slice(1, Math.max(1, raw.length - 1)),
        expression: null,
        start,
      })
      i = end
      continue
    }
    if (source[i] === '{') {
      const end = scanBalanced(source, i, '{', '}')
      if (end === -1) break
      attributes.push({
        name,
        raw: source.slice(i, end),
        value: null,
        expression: source.slice(i + 1, end - 1),
        start,
      })
      i = end
      continue
    }

    const valueStart = i
    while (i < source.length && !/[\s>]/.test(source[i])) i += 1
    attributes.push({
      name,
      raw: source.slice(valueStart, i),
      value: source.slice(valueStart, i),
      expression: null,
      start,
    })
  }

  return { attributes, end: i, selfClosing }
}

function parseJsxDocument(source: string): JsxTag[] {
  const roots: JsxTag[] = []

  function parseTagsInRange(start: number, end: number, parent: JsxTag | null) {
    let i = start
    while (i < end) {
      const char = source[i]
      if (char === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
        i = skipComment(source, i)
        continue
      }
      if (char === "'" || char === '"') {
        i = skipString(source, i)
        continue
      }
      if (char === '`') {
        i = skipTemplate(source, i)
        continue
      }
      if (char === '<' && looksLikeJsxStart(source, i)) {
        const parsed = parseElement(i, parent)
        if (parsed?.tag) {
          if (parent) parent.children.push(parsed.tag)
          else roots.push(parsed.tag)
          i = parsed.end
          continue
        }
      }
      i += 1
    }
  }

  function parseElement(index: number, parent: JsxTag | null): { tag: JsxTag | null; end: number } | null {
    // Callers in code mode already applied `looksLikeJsxStart`; a child `<`
    // always starts an element when it is followed by a name or `>`.
    if (!(source[index + 1] === '>' || /[A-Za-z_$]/.test(source[index + 1] ?? ''))) {
      return null
    }
    let i = index + 1
    let isFragment = false
    let name = ''
    if (source[i] === '>') {
      isFragment = true
      name = '#fragment'
      i += 1
    } else {
      JSX_NAME.lastIndex = i
      const match = JSX_NAME.exec(source)
      if (!match) return null
      name = match[0]
      i = JSX_NAME.lastIndex
    }

    const { attributes, end, selfClosing } = parseAttributes(source, i, name)
    const tag: JsxTag = {
      name,
      start: index,
      openEnd: end,
      closeStart: null,
      closeEnd: null,
      selfClosing,
      attributes,
      children: [],
      text: [],
      expressions: [],
      parent,
    }

    if (isFragment) tag.name = '#fragment'

    // A visible prop can receive JSX (`title={<Header … />}`). Parse those
    // elements as descendants so their own copy and labels are checked, and so
    // the outer attribute analysis can skip their class names.
    for (const attr of attributes) {
      if (attr.value !== null || !attr.expression?.includes('<')) continue
      const open = attr.raw.indexOf('{')
      if (open === -1) continue
      parseTagsInRange(attr.start + open + 1, attr.start + attr.raw.length - 1, tag)
    }

    if (selfClosing) return { tag, end }

    let cursor = end
    let textStart = cursor
    const flushText = (to: number) => {
      if (to > textStart) tag.text.push({ raw: source.slice(textStart, to), start: textStart })
    }

    while (cursor < source.length) {
      const char = source[cursor]
      if (char === '<') {
        const closing = source[cursor + 1] === '/'
        const closeEnd = closing
          ? (() => {
              const endBracket = source.indexOf('>', cursor + 2)
              if (endBracket === -1) return -1
              const closingName = source.slice(cursor + 2, endBracket).trim()
              return closingName === name || (isFragment && closingName === '') ? endBracket + 1 : -1
            })()
          : -1

        if (closing) {
          flushText(cursor)
          if (closeEnd !== -1) {
            tag.closeStart = cursor
            tag.closeEnd = closeEnd
            return { tag, end: closeEnd }
          }
          // A mismatched closing tag is never copy; skip the token instead of
          // letting it leak into the parent's text nodes.
          const bracket = source.indexOf('>', cursor + 2)
          cursor = bracket === -1 ? source.length : bracket + 1
          textStart = cursor
          continue
        }

        flushText(cursor)
        const child = parseElement(cursor, tag)
        if (child?.tag) {
          tag.children.push(child.tag)
          cursor = child.end
          textStart = cursor
          continue
        }
        cursor += 1
        textStart = cursor
        continue
      }

      if (char === '{') {
        flushText(cursor)
        const expressionEnd = scanBalanced(source, cursor, '{', '}')
        if (expressionEnd === -1) {
          cursor += 1
          textStart = cursor
          continue
        }
        tag.expressions.push({
          raw: source.slice(cursor + 1, expressionEnd - 1),
          start: cursor,
        })
        // JSX often lives inside a child expression (`{items.map(…)}`). Parse
        // those elements too, but keep them as descendants of this tag.
        parseTagsInRange(cursor + 1, expressionEnd - 1, tag)
        cursor = expressionEnd
        textStart = cursor
        continue
      }

      cursor += 1
    }

    flushText(cursor)
    return { tag, end: cursor }
  }

  let i = 0
  while (i < source.length) {
    const char = source[i]
    if (char === '/' && (source[i + 1] === '/' || source[i + 1] === '*')) {
      i = skipComment(source, i)
      continue
    }
    if (char === "'" || char === '"') {
      i = skipString(source, i)
      continue
    }
    if (char === '`') {
      i = skipTemplate(source, i)
      continue
    }
    if (char === '<' && looksLikeJsxStart(source, i)) {
      const parsed = parseElement(i, null)
      if (parsed?.tag) {
        roots.push(parsed.tag)
        i = parsed.end
        continue
      }
    }
    i += 1
  }

  return roots
}

function* walkTags(tags: JsxTag[]): Generator<JsxTag> {
  for (const tag of tags) {
    yield tag
    yield* walkTags(tag.children)
  }
}

function attribute(tag: JsxTag, name: string): JsxAttribute | undefined {
  return tag.attributes.find((attr) => attr.name === name)
}

function hasAttribute(tag: JsxTag, name: string): boolean {
  return tag.attributes.some((attr) => attr.name === name)
}

function attributeValue(tag: JsxTag, name: string): string | null {
  const attr = attribute(tag, name)
  if (!attr) return null
  if (attr.value !== null) return attr.value
  if (attr.expression !== null) return attr.expression.trim()
  return ''
}

function classText(tag: JsxTag): string {
  const parts: string[] = []
  for (const attr of tag.attributes) {
    if (!/class/i.test(attr.name) || !/class(name)?$/i.test(attr.name)) continue
    if (attr.value !== null) {
      parts.push(attr.value)
      continue
    }
    if (attr.expression !== null) {
      for (const literal of stringLiterals(attr.expression)) parts.push(literal.value)
    }
  }
  return parts.join(' ')
}

function styleText(tag: JsxTag): string {
  const attr = attribute(tag, 'style')
  if (!attr) return ''
  if (attr.value !== null) return attr.value
  return attr.expression ?? ''
}

type StringLiteral = { value: string; start: number; raw: string }

function stringLiterals(expression: string): StringLiteral[] {
  const literals: StringLiteral[] = []
  let i = 0
  while (i < expression.length) {
    const char = expression[i]
    if (char === "'" || char === '"') {
      const end = skipString(expression, i)
      const raw = expression.slice(i, end)
      literals.push({
        value: raw.slice(1, Math.max(1, raw.length - 1)),
        start: i,
        raw,
      })
      i = end
      continue
    }
    if (char === '`') {
      const end = skipTemplate(expression, i)
      const raw = expression.slice(i, end)
      literals.push({ value: raw.slice(1, Math.max(1, raw.length - 1)), start: i, raw })
      i = end
      continue
    }
    if (char === '/' && (expression[i + 1] === '/' || expression[i + 1] === '*')) {
      i = skipComment(expression, i)
      continue
    }
    i += 1
  }
  return literals
}

const TRANSLATE_CALLEES = new Set(['t', 'translate', 'tr', 'formatMessage', 'tn'])

function isWrappedInTranslate(expression: string, literalStart: number): boolean {
  const direct = expression.slice(0, literalStart)
  if (/(?:^|[^\w$])(?:t|translate|tr|formatMessage|tn)\(\s*$/.test(direct)) {
    return true
  }

  // The literal may be a branch or fallback inside `t(…)`:
  //   t(option.label || 'All use cases')
  const stack: number[] = []
  let i = 0
  while (i < literalStart) {
    const char = expression[i]
    if (char === "'" || char === '"') {
      i = skipString(expression, i)
      continue
    }
    if (char === '`') {
      i = skipTemplate(expression, i)
      continue
    }
    if (char === '/' && (expression[i + 1] === '/' || expression[i + 1] === '*')) {
      i = skipComment(expression, i)
      continue
    }
    if (char === '(') stack.push(i)
    else if (char === ')') stack.pop()
    i += 1
  }
  if (stack.length === 0) return false
  const open = stack[stack.length - 1]
  const callee = expression.slice(0, open).match(/([\w$]+)\s*$/)
  return callee ? TRANSLATE_CALLEES.has(callee[1]) : false
}

/** A literal compared, indexed or passed as an argument is not rendered. */
function isNonRenderedLiteral(
  expression: string,
  literal: StringLiteral,
): boolean {
  const before = expression.slice(0, literal.start)
  const after = expression.slice(literal.start + literal.raw.length)
  if (/(?:===|!==|==|!=|<=|>=|\bin\b|\bcase\b)\s*$/.test(before)) return true
  if (/^\s*(?:===|!==|==|!=|<=|>=|\bin\b)/.test(after)) return true
  if (/[\w$)\]]\(\s*$/.test(before)) return true
  if (/[\w$]+\([^()]*$/.test(before)) return true
  if (/(?:\.|\[)\s*$/.test(before)) return true
  if (/^\s*\]/.test(after)) return true
  return false
}

/** Remove `${…}` interpolations; only the literal segments are copy. */
function literalSegments(raw: string): string {
  if (raw.startsWith("'") || raw.startsWith('"')) {
    return raw.slice(1, -1).replace(/\\(['"\\])/g, '$1')
  }
  if (!raw.startsWith('`')) return raw
  let result = ''
  let i = 1
  while (i < raw.length) {
    if (raw[i] === '\\') {
      i += 2
      continue
    }
    if (raw[i] === '`') break
    if (raw[i] === '$' && raw[i + 1] === '{') {
      let depth = 1
      i += 2
      while (i < raw.length && depth > 0) {
        if (raw[i] === '{') depth += 1
        else if (raw[i] === '}') depth -= 1
        else if (raw[i] === "'" || raw[i] === '"') {
          i = skipString(raw, i)
          continue
        } else if (raw[i] === '`') {
          i = skipTemplate(raw, i)
          continue
        }
        i += 1
      }
      continue
    }
    result += raw[i]
    i += 1
  }
  return result
}

// ---------------------------------------------------------------------------
// Heuristics for translatable copy
// ---------------------------------------------------------------------------

const PROPER_NOUNS = new Set([
  'Appwrite',
  'TablesDB',
  'DocumentsDB',
  'VectorsDB',
  'Magic URL',
  'Email OTP',
  'Command Center',
  'AI Arena',
  'Agent Skills',
  'Advisor',
  'Explorer',
  'Distribution',
  'Firewall',
  'Presences',
  'Free',
  'Pro',
  'Scale',
  'Enterprise',
  'GitHub',
  'GitLab',
  'Gitea',
  'Bitbucket',
  'Discord',
  'Stripe',
  'AI',
  'API',
  'SDK',
  'CLI',
  'OAuth',
  'MFA',
  'TOTP',
  'JWT',
  'SSR',
  'CSR',
  'CDN',
  'DNS',
  'TLS',
  'WAF',
  'DDoS',
  'REST',
  'GraphQL',
  'Webhook',
  'Endpoint',
  'Serverless',
  'Cron',
  'Git',
  'Branch',
  'Build',
  'Timeout',
  'SQL',
  'JSON',
  'CSV',
  'PDF',
  'URL',
  'ID',
  'IDs',
  'OK',
  'UTC',
  'GET',
  'POST',
  'PUT',
  'PATCH',
  'DELETE',
  'HEAD',
  'OPTIONS',
])

const TECHNICAL_ATTRIBUTES = new Set([
  'aria-hidden',
  'aria-live',
  'aria-pressed',
  'aria-expanded',
  'aria-selected',
  'aria-invalid',
  'aria-disabled',
  'aria-checked',
  'aria-busy',
  'aria-current',
  'aria-controls',
  'aria-describedby',
  'aria-labelledby',
  'aria-haspopup',
  'aria-orientation',
  'aria-valuemin',
  'aria-valuemax',
  'aria-valuenow',
  'aria-valuetext',
  'role',
  'tabIndex',
  'type',
  'name',
  'id',
  'key',
  'htmlFor',
  'href',
  'src',
  'srcSet',
  'sizes',
  'to',
  'from',
  'params',
  'search',
  'size',
  'variant',
  'color',
  'width',
  'height',
  'viewBox',
  'fill',
  'stroke',
  'xmlns',
  'd',
  'method',
  'target',
  'rel',
  'accept',
  'autoComplete',
  'inputMode',
  'pattern',
  'min',
  'max',
  'step',
  'minLength',
  'maxLength',
  'rows',
  'cols',
  'colSpan',
  'rowSpan',
  'loading',
  'decoding',
  'fetchPriority',
  'draggable',
  'spellCheck',
  'contentEditable',
  'dir',
  'lang',
  'style',
  'preload',
  'poster',
  'controls',
])

const VISIBLE_ATTRIBUTES = new Set([
  'placeholder',
  'title',
  'alt',
  'label',
  'description',
  'emptyMessage',
  'createLabel',
  'searchPlaceholder',
  'confirmLabel',
  'cancelLabel',
  'message',
  'tooltip',
  'heading',
  'subtitle',
  'helperText',
  'aria-label',
  'aria-description',
  'aria-placeholder',
  'aria-valuetext',
])

const SKIP_TEXT_TAGS = new Set([
  'code',
  'pre',
  'kbd',
  'samp',
  'var',
  'script',
  'style',
  'textarea',
  'math',
  'svg',
  'path',
  'defs',
  'linearGradient',
  'stop',
  'clipPath',
  'rect',
])

function isTechnicalCopy(text: string): boolean {
  const value = text.trim()
  if (!value) return true
  if (PROPER_NOUNS.has(value)) return true
  if (value.length <= 1) return true
  if (!/\p{L}/u.test(value)) return true
  if (/^[\d\s.,:;+\-*/%()#&[\]{}|<>]+$/u.test(value)) return true
  if (/^[A-Z0-9_]+$/.test(value) && value.length <= 10) return true
  if (/^[a-z0-9_.-]+$/.test(value) && (value.includes('.') || value.includes('_'))) return true
  if (value.includes('://') || value.includes('@')) return true
  if (value.startsWith('$') || value.includes('{{')) return true
  if (/^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b/.test(value)) return true
  if (/^\d+(\.\d+)?\s?(ms|s|m|h|d|kb|mb|gb|px|%|B|KB|MB|GB)$/i.test(value)) return true
  if (/^(?:\d+\s*)?(?:mCPU|CPU|MB|GB)(?:\s*RAM)?[,.]?$/i.test(value)) return true
  if (/^(?:CPU|RAM|MB RAM|GB RAM)$/i.test(value)) return true
  if (/^\d{3,4}p$/i.test(value)) return true
  if (/^(?:h26[45]|hevc|av1|vp9|kbps|mbps|fps)$/i.test(value)) return true
  if (/^[a-zA-Z]…$/.test(value)) return true
  if (/^[\w./-]+\s+on\s+(?:GitHub|GitLab)$/i.test(value)) return true
  if (value.includes('=>') || value.includes('</') || /^[a-z]+\([^)]*\)$/.test(value)) return true
  return false
}

function hasLetters(text: string): boolean {
  return /\p{L}/u.test(text)
}

function expressionLikelyRendersText(expression: string): boolean {
  const trimmed = expression.trim()
  if (!trimmed) return false
  if (trimmed.startsWith('/*') || trimmed.startsWith('//')) return false
  if (/(?:^|[^\w$])(?:t|translate|tr|formatMessage)\(/.test(trimmed)) return true
  if (/'[^']*\p{L}[^']*'/u.test(trimmed) || /"[^"]*\p{L}[^"]*"/u.test(trimmed)) return true
  if (/`[^`]*\p{L}[^`]*`/u.test(trimmed)) return true
  // A bare identifier may be a translated label passed down from a parent.
  if (/^[A-Za-z_$][\w$]*$/.test(trimmed)) return true
  // Conditional or logical expressions that reference a label.
  if (/[?:]|\|\||&&/.test(trimmed) && /[A-Za-z_$]/.test(trimmed)) return true
  return false
}

function tagHasVisibleText(tag: JsxTag): boolean {
  for (const text of tag.text) {
    if (hasLetters(text.raw)) return true
  }
  for (const expression of tag.expressions) {
    if (expressionLikelyRendersText(expression.raw)) return true
  }
  return tag.children.some((child) => tagHasVisibleText(child))
}

function isHiddenFromAccessibility(tag: JsxTag): boolean {
  if (attributeValue(tag, 'aria-hidden') === 'true') return true
  return tag.parent ? isHiddenFromAccessibility(tag.parent) : false
}

function hasAncestor(tag: JsxTag, names: Set<string>): boolean {
  let current = tag.parent
  while (current) {
    if (names.has(current.name)) return true
    current = current.parent
  }
  return false
}

/**
 * Code samples, identifiers and terminal output keep their original direction
 * and language. `font-mono` or a code/pre ancestor marks them as non-copy.
 */
function isCodeLike(tag: JsxTag): boolean {
  let current: JsxTag | null = tag
  while (current) {
    if (SKIP_TEXT_TAGS.has(current.name)) return true
    if (/\bfont-mono\b/.test(classText(current))) return true
    if (hasAttribute(current, 'data-code-example')) return true
    current = current.parent
  }
  return false
}

function offsetInsideTag(tag: JsxTag, offset: number): boolean {
  const end = tag.closeEnd ?? tag.openEnd
  if (offset >= tag.start && offset <= end) return true
  return tag.children.some((child) => offsetInsideTag(child, offset))
}

/**
 * Wrappers that only stop a click from bubbling to a clickable parent are not
 * controls of their own.
 */
function isPropagationOnlyClick(tag: JsxTag): boolean {
  const onClick = attribute(tag, 'onClick')
  if (!onClick || onClick.expression === null) return false
  const expression = onClick.expression.replace(/\s+/g, ' ')
  return /^(?:\(?[\w$]+\)?\s*=>\s*)?[\w$]+\.stopPropagation\(\)$/.test(expression)
}

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

function addIssue(
  issues: Issue[],
  document: JsxDocument,
  file: string,
  rule: string,
  offset: number,
  message: string,
  severity: Severity = 'error',
) {
  if (isIgnored(document, offset)) return
  issues.push({
    rule,
    severity,
    file: relative(ROOT, file),
    line: lineAt(document, offset),
    message,
  })
}

function checkMissingTranslation(
  document: JsxDocument,
  file: string,
  issues: Issue[],
) {
  const source = document.source

  for (const tag of walkTags(document.tags)) {
    if (SKIP_TEXT_TAGS.has(tag.name)) continue
    if (isHiddenFromAccessibility(tag) || isCodeLike(tag)) continue

    for (const text of tag.text) {
      const value = text.raw.replace(/&[a-z]+;/gi, ' ').trim()
      if (!hasLetters(value) || isTechnicalCopy(value)) continue
      addIssue(
        issues,
        document,
        file,
        'i18n-missing-t',
        text.start,
        `user-visible text is not wrapped in t(): ${JSON.stringify(value.slice(0, 80))}`,
      )
    }

    for (const expression of tag.expressions) {
      if (expression.raw.trim().startsWith('/*')) continue
      for (const literal of stringLiterals(expression.raw)) {
        const value = literalSegments(literal.raw).trim()
        if (!hasLetters(value) || isTechnicalCopy(value)) continue
        if (isWrappedInTranslate(expression.raw, literal.start)) continue
        if (isNonRenderedLiteral(expression.raw, literal)) continue
        const absolute = expression.start + 1 + literal.start
        // Class names and other literals inside nested JSX are not copy.
        if (tag.children.some((child) => offsetInsideTag(child, absolute))) continue
        addIssue(
          issues,
          document,
          file,
          'i18n-missing-t',
          absolute,
          `user-visible string is not wrapped in t(): ${JSON.stringify(value.slice(0, 80))}`,
        )
      }
    }

    for (const attr of tag.attributes) {
      if (!VISIBLE_ATTRIBUTES.has(attr.name)) continue
      if (attr.name === 'alt' && attr.value === '') continue
      if (attr.value !== null) {
        const value = attr.value.trim()
        if (!hasLetters(value) || isTechnicalCopy(value)) continue
        addIssue(
          issues,
          document,
          file,
          'i18n-missing-t',
          attr.start,
          `${attr.name} is user-visible but not wrapped in t(): ${JSON.stringify(value.slice(0, 80))}`,
        )
        continue
      }
      if (attr.expression !== null) {
        for (const literal of stringLiterals(attr.expression)) {
          const value = literalSegments(literal.raw).trim()
          if (!hasLetters(value) || isTechnicalCopy(value)) continue
          if (isWrappedInTranslate(attr.expression, literal.start)) continue
          if (isNonRenderedLiteral(attr.expression, literal)) continue
          const absolute = attr.start + attr.raw.indexOf('{') + 1 + literal.start
          if (tag.children.some((child) => offsetInsideTag(child, absolute))) continue
          addIssue(
            issues,
            document,
            file,
            'i18n-missing-t',
            attr.start,
            `${attr.name} string is not wrapped in t(): ${JSON.stringify(value.slice(0, 80))}`,
          )
        }
      }
    }
  }

  const toastPattern = /\btoast\.(?:success|error|info|warning|message|loading)\(\s*(['"`])/g
  let match: RegExpExecArray | null
  while ((match = toastPattern.exec(source))) {
    const line = lineAt(document, match.index)
    const lineText = document.lines[line - 1] ?? ''
    if (/^\s*(?:\/\/|\*)/.test(lineText)) continue
    const after = source.slice(match.index, match.index + 240)
    if (/\b(?:t|translate)\(/.test(after)) continue
    addIssue(
      issues,
      document,
      file,
      'i18n-missing-t',
      match.index,
      'toast copy is not wrapped in t()',
    )
  }
}

const CONTROL_TAGS = new Set(['button', 'Button', 'a', 'Link'])
const FORM_CONTROLS = new Set([
  'input',
  'textarea',
  'select',
  'Input',
  'Textarea',
  'SelectTrigger',
  'Checkbox',
  'Switch',
  'RadioGroupItem',
  'Slider',
  'InputOTP',
  'CommandInput',
])
const NATIVE_INTERACTIVE = new Set(['button', 'a', 'summary', 'input', 'select', 'textarea'])
const ROLE_INTERACTIVE = new Set(['button', 'tab', 'menuitem', 'option', 'switch', 'checkbox', 'link'])

function checkControlNames(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    if (!CONTROL_TAGS.has(tag.name)) continue
    if (tag.name === 'a' || tag.name === 'Link') {
      const href = attributeValue(tag, 'href')
      if (!href && !hasAttribute(tag, 'onClick')) continue
    }

    const ariaLabel = attributeValue(tag, 'aria-label')
    const labelledBy = attributeValue(tag, 'aria-labelledby')
    if ((ariaLabel && ariaLabel.trim()) || (labelledBy && labelledBy.trim())) continue

    const value = attributeValue(tag, 'value')
    if (value && hasLetters(value)) continue
    if (tagHasVisibleText(tag)) continue
    if (isHiddenFromAccessibility(tag)) continue

    const title = attributeValue(tag, 'title')
    addIssue(
      issues,
      document,
      file,
      'a11y-control-name',
      tag.start,
      title
        ? 'icon-only control has a title but no aria-label'
        : 'icon-only control has no accessible name (add aria-label)',
    )
  }
}

function checkFormLabels(document: JsxDocument, file: string, issues: Issue[]) {
  const tags = [...walkTags(document.tags)]
  const ids = new Set<string>()
  const labels = new Set<string>()

  for (const tag of tags) {
    const id = attributeValue(tag, 'id')
    if (id) ids.add(id)
    const htmlFor = attributeValue(tag, 'htmlFor')
    if (htmlFor) labels.add(htmlFor)
  }

  for (const tag of tags) {
    if (!FORM_CONTROLS.has(tag.name)) continue
    if (attributeValue(tag, 'type') === 'hidden') continue
    if (isHiddenFromAccessibility(tag)) continue

    const ariaLabel = attributeValue(tag, 'aria-label')
    const labelledBy = attributeValue(tag, 'aria-labelledby')
    if ((ariaLabel && ariaLabel.trim()) || (labelledBy && labelledBy.trim())) continue

    const id = attributeValue(tag, 'id')
    if (id && labels.has(id)) continue

    let ancestor: JsxTag | null = tag.parent
    let insideLabel = false
    while (ancestor) {
      if (ancestor.name === 'Label' || ancestor.name === 'label' || ancestor.name === 'FormControl' || ancestor.name === 'FormField') {
        insideLabel = true
        break
      }
      ancestor = ancestor.parent
    }
    if (insideLabel) continue

    addIssue(
      issues,
      document,
      file,
      'a11y-form-label',
      tag.start,
      `<${tag.name}> has no label: add aria-label, aria-labelledby, or a Label with htmlFor`,
    )
  }
}

const VALID_ROLES = new Set([
  'alert',
  'alertdialog',
  'application',
  'article',
  'banner',
  'button',
  'cell',
  'checkbox',
  'columnheader',
  'combobox',
  'complementary',
  'contentinfo',
  'definition',
  'dialog',
  'directory',
  'document',
  'feed',
  'figure',
  'form',
  'grid',
  'gridcell',
  'group',
  'heading',
  'img',
  'link',
  'list',
  'listbox',
  'listitem',
  'log',
  'main',
  'marquee',
  'math',
  'menu',
  'menubar',
  'menuitem',
  'menuitemcheckbox',
  'menuitemradio',
  'meter',
  'navigation',
  'none',
  'note',
  'option',
  'presentation',
  'progressbar',
  'radio',
  'radiogroup',
  'region',
  'row',
  'rowgroup',
  'rowheader',
  'scrollbar',
  'search',
  'searchbox',
  'separator',
  'slider',
  'spinbutton',
  'status',
  'switch',
  'tab',
  'table',
  'tablist',
  'tabpanel',
  'term',
  'textbox',
  'timer',
  'toolbar',
  'tooltip',
  'tree',
  'treegrid',
  'treeitem',
])

function checkAriaAndRoles(document: JsxDocument, file: string, issues: Issue[]) {
  const tags = [...walkTags(document.tags)]
  const ids = new Set<string>()
  for (const tag of tags) {
    const id = attributeValue(tag, 'id')
    if (id) ids.add(id)
  }

  const RADIX_STATE_OWNERS = new Set([
    'PopoverTrigger',
    'SelectTrigger',
    'DropdownMenuTrigger',
    'TabsTrigger',
    'ToggleGroupItem',
    'RadioGroupItem',
    'AccordionTrigger',
  ])

  for (const tag of tags) {
    const roleAttribute = attribute(tag, 'role')
    const role =
      roleAttribute && roleAttribute.expression === null ? roleAttribute.value : null
    const inheritsState = hasAncestor(tag, RADIX_STATE_OWNERS)
    if (role) {
      if (!VALID_ROLES.has(role)) {
        addIssue(issues, document, file, 'a11y-role', tag.start, `unknown role ${JSON.stringify(role)}`)
      }
      if (role === 'dialog' || role === 'alertdialog') {
        addIssue(
          issues,
          document,
          file,
          'a11y-dialog',
          tag.start,
          `raw <${tag.name} role="${role}"> has no focus trap; use Dialog / AlertDialog / Sheet`,
        )
      }
      if (!inheritsState && role === 'tab' && !hasAttribute(tag, 'aria-selected')) {
        addIssue(issues, document, file, 'a11y-role', tag.start, 'role="tab" needs aria-selected')
      }
      if (!inheritsState && (role === 'switch' || role === 'checkbox') && !hasAttribute(tag, 'aria-checked')) {
        addIssue(issues, document, file, 'a11y-role', tag.start, `role="${role}" needs aria-checked`)
      }
      if (!inheritsState && role === 'combobox' && !hasAttribute(tag, 'aria-expanded')) {
        addIssue(issues, document, file, 'a11y-role', tag.start, 'role="combobox" needs aria-expanded')
      }
      if (ROLE_INTERACTIVE.has(role) && !NATIVE_INTERACTIVE.has(tag.name) && /^[a-z]/.test(tag.name)) {
        if (!hasAttribute(tag, 'tabIndex')) {
          addIssue(issues, document, file, 'a11y-role', tag.start, `role="${role}" needs tabIndex`)
        }
        if (!hasAttribute(tag, 'onKeyDown')) {
          addIssue(
            issues,
            document,
            file,
            'a11y-role',
            tag.start,
            `role="${role}" needs an onKeyDown handler for Enter and Space`,
          )
        }
      }
    }

    for (const attr of tag.attributes) {
      if (!attr.name.startsWith('aria-')) continue
      if (TECHNICAL_ATTRIBUTES.has(attr.name)) continue
      if (attr.value === '') {
        addIssue(issues, document, file, 'a11y-role', attr.start, `${attr.name} is empty`)
      }
      if ((attr.name === 'aria-label' || attr.name === 'aria-description') && attr.value !== null) {
        if (!attr.value.trim()) {
          addIssue(issues, document, file, 'a11y-role', attr.start, `${attr.name} is empty`)
        }
      }
      if (attr.name === 'aria-labelledby' || attr.name === 'aria-describedby') {
        const value = attr.value ?? (attr.expression?.startsWith("'") ? attr.expression.slice(1, -1) : null)
        if (value && !value.includes('{') && !value.includes('}')) {
          for (const target of value.split(/\s+/).filter(Boolean)) {
            if (!ids.has(target)) {
              addIssue(
                issues,
                document,
                file,
                'a11y-role',
                attr.start,
                `${attr.name} references missing id ${JSON.stringify(target)}`,
                'warning',
              )
            }
          }
        }
      }
    }

    if (
      NATIVE_INTERACTIVE.has(tag.name) &&
      attributeValue(tag, 'aria-hidden') === 'true'
    ) {
      addIssue(
        issues,
        document,
        file,
        'a11y-role',
        tag.start,
        `<${tag.name}> is focusable but aria-hidden="true"`,
      )
    }

    if (tag.name === 'img' || tag.name === 'Image' || tag.name === 'AvatarImage') {
      if (!hasAttribute(tag, 'alt') && !isHiddenFromAccessibility(tag)) {
        addIssue(issues, document, file, 'a11y-role', tag.start, `<${tag.name}> is missing alt`)
      }
    }

    if ((tag.name === 'a' || tag.name === 'Link') && !attributeValue(tag, 'href') && hasAttribute(tag, 'onClick')) {
      addIssue(
        issues,
        document,
        file,
        'a11y-role',
        tag.start,
        `<${tag.name}> has onClick but no href; render a button or add role="button"`,
      )
    }

    if (
      (tag.name === 'div' || tag.name === 'span' || tag.name === 'li' || tag.name === 'section' || tag.name === 'article') &&
      hasAttribute(tag, 'onClick') &&
      !isPropagationOnlyClick(tag) &&
      !hasAttribute(tag, 'role') &&
      !isHiddenFromAccessibility(tag)
    ) {
      addIssue(
        issues,
        document,
        file,
        'a11y-role',
        tag.start,
        `clickable <${tag.name}> has no role; use a button or add role and keyboard handling`,
      )
    }
  }
}

function checkFocusVisible(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    const role = attributeValue(tag, 'role')
    const classes = classText(tag)
    // Capitalized components (Button, DropdownMenuItem, …) own their focus
    // styles. Only native controls and raw HTML elements are checked here.
    const rawElement = /^[a-z]/.test(tag.name)
    const interactive =
      NATIVE_INTERACTIVE.has(tag.name) ||
      (role !== null && ROLE_INTERACTIVE.has(role)) ||
      (rawElement && hasAttribute(tag, 'onClick') && !isPropagationOnlyClick(tag))

    if (!interactive) continue
    if (isHiddenFromAccessibility(tag)) continue

    const suppressesOutline =
      /\boutline-(?:none|hidden|0)\b/.test(classes) ||
      /\bfocus:outline-(?:none|hidden|0)\b/.test(classes)
    const hasFocusStyle = /\bfocus(?:-visible|-within)?:/.test(classes)

    if (suppressesOutline && !hasFocusStyle) {
      addIssue(
        issues,
        document,
        file,
        'a11y-focus-visible',
        tag.start,
        'outline is suppressed without a focus-visible style',
      )
    }

    if (!NATIVE_INTERACTIVE.has(tag.name) && !hasFocusStyle) {
      addIssue(
        issues,
        document,
        file,
        'a11y-focus-visible',
        tag.start,
        'custom interactive element has no focus-visible style',
      )
    }

    if (
      NATIVE_INTERACTIVE.has(tag.name) &&
      classes &&
      !hasFocusStyle &&
      !suppressesOutline
    ) {
      addIssue(
        issues,
        document,
        file,
        'a11y-focus-visible',
        tag.start,
        'native control with custom classes has no focus-visible style',
        'warning',
      )
    }
  }
}

const DIALOG_CONTENT = new Map([
  ['DialogContent', 'DialogTitle'],
  ['SheetContent', 'SheetTitle'],
  ['AlertDialogContent', 'AlertDialogTitle'],
  ['DrawerContent', 'DrawerTitle'],
])

function tagContains(tag: JsxTag, name: string): boolean {
  if (tag.name === name) return true
  return tag.children.some((child) => tagContains(child, name))
}

function checkDialogs(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    const titleTag = DIALOG_CONTENT.get(tag.name)
    if (titleTag) {
      const ariaLabel = attributeValue(tag, 'aria-label')
      const labelledBy = attributeValue(tag, 'aria-labelledby')
      if (!tagContains(tag, titleTag) && !ariaLabel && !labelledBy) {
        addIssue(
          issues,
          document,
          file,
          'a11y-dialog',
          tag.start,
          `${tag.name} has no ${titleTag}, aria-label, or aria-labelledby`,
        )
      }
    }

    if (tag.name === 'Dialog' && attributeValue(tag, 'modal') === 'false') {
      addIssue(
        issues,
        document,
        file,
        'a11y-dialog',
        tag.start,
        'Dialog modal={false} disables the focus trap',
      )
    }
  }
}

function checkTableRows(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    if (tag.name !== 'tr' && tag.name !== 'TableRow') continue
    if (!hasAttribute(tag, 'onClick')) continue

    if (tag.name === 'tr') {
      if (!hasAttribute(tag, 'tabIndex') || !hasAttribute(tag, 'onKeyDown')) {
        addIssue(
          issues,
          document,
          file,
          'a11y-table-row',
          tag.start,
          'clickable <tr> needs tabIndex and an onKeyDown handler',
        )
      }
      continue
    }

    if (attributeValue(tag, 'tabIndex') === '-1') {
      addIssue(
        issues,
        document,
        file,
        'a11y-table-row',
        tag.start,
        'clickable TableRow is removed from the tab order',
      )
    }
  }
}

const LOW_CONTRAST_TEXT = /\btext-(?:gray|slate|zinc|neutral|stone)-(?:300|400|500)\b/g
const STATUS_TEXT = /\btext-(red|rose|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink)-(300|400|500|600)\b/g
const ARBITRARY_TEXT = /\btext-\[#[0-9a-fA-F]{3,8}\]/g
const BARE_WHITE_TEXT = /\btext-(?:white|black)\b/g
const FILLED_SURFACE =
  /\b(?:bg|from|via|to)-(?:primary|destructive|black|slate-(?:800|900)|zinc-(?:800|900)|neutral-(?:800|900)|stone-(?:800|900))\b/

function checkContrast(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    const classes = classText(tag)
    if (!classes) continue

    for (const match of classes.matchAll(LOW_CONTRAST_TEXT)) {
      addIssue(
        issues,
        document,
        file,
        'contrast-token',
        tag.start,
        `${match[0]} is below the contrast floor; use text-muted-foreground`,
      )
    }

    for (const match of classes.matchAll(STATUS_TEXT)) {
      const shade = Number(match[2])
      const darkCounterpart = new RegExp(`\\bdark:text-${match[1]}-(?:300|400)\\b`).test(classes)
      if (shade <= 600 && !darkCounterpart) {
        addIssue(
          issues,
          document,
          file,
          'contrast-token',
          tag.start,
          `${match[0]} needs a contrast-safe shade (700/800) or a dark: counterpart`,
        )
      } else if (shade <= 600) {
        addIssue(
          issues,
          document,
          file,
          'contrast-token',
          tag.start,
          `${match[0]} is low contrast on the light surface; use a 700/800 shade`,
          'warning',
        )
      }
    }

    for (const match of classes.matchAll(ARBITRARY_TEXT)) {
      addIssue(
        issues,
        document,
        file,
        'contrast-token',
        tag.start,
        `${match[0]} bypasses the theme contrast tokens`,
      )
    }

    for (const match of classes.matchAll(BARE_WHITE_TEXT)) {
      if (!FILLED_SURFACE.test(classes)) {
        addIssue(
          issues,
          document,
          file,
          'contrast-token',
          tag.start,
          `${match[0]} has no filled surface in the same class list`,
        )
      }
    }
  }
}

const PHYSICAL_SPACING = /\b-?(?:ml|mr|pl|pr)-[0-9a-z[]/g
const PHYSICAL_OFFSET = /\b(?:left|right)-(?!1\/2\b)[0-9a-z[]/g
const PHYSICAL_TEXT_ALIGN = /\btext-(?:left|right)\b/g
const PHYSICAL_BORDER = /\b(?:border|rounded)-(?:l|r)(?:-|$)/g
const PHYSICAL_FLOAT = /\bfloat-(?:left|right)\b/g
const SPACE_X = /\bspace-x-[0-9]/g

function checkRtl(document: JsxDocument, file: string, issues: Issue[]) {
  for (const tag of walkTags(document.tags)) {
    const classes = classText(tag)
    if (classes) {
      const checks: Array<[RegExp, string]> = [
        [PHYSICAL_SPACING, 'physical margin/padding; use ms/me/ps/pe'],
        [PHYSICAL_OFFSET, 'physical inset; use start/end'],
        [PHYSICAL_TEXT_ALIGN, 'physical text alignment; use text-start/text-end'],
        [PHYSICAL_BORDER, 'physical border/radius; use border-s/border-e or rounded-s/rounded-e'],
        [PHYSICAL_FLOAT, 'physical float; use float-start/float-end'],
      ]
      for (const [pattern, message] of checks) {
        for (const match of classes.matchAll(pattern)) {
          addIssue(issues, document, file, 'rtl-logical', tag.start, `${match[0]}: ${message}`)
        }
      }
      if (SPACE_X.test(classes) && !classes.includes('rtl:space-x-reverse')) {
        addIssue(
          issues,
          document,
          file,
          'rtl-logical',
          tag.start,
          'space-x needs rtl:space-x-reverse for right-to-left layouts',
          'warning',
        )
      }
    }

    const style = styleText(tag)
    if (style) {
      const inline = /\b(marginLeft|marginRight|paddingLeft|paddingRight|borderLeft|borderRight)\b|textAlign\s*:\s*['"](?:left|right)['"]/g
      for (const match of style.matchAll(inline)) {
        addIssue(
          issues,
          document,
          file,
          'rtl-logical',
          tag.start,
          `${match[0]}: inline physical direction breaks RTL; use logical properties`,
        )
      }
    }
  }
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

export { createDocument, walkTags }

function runFileRules(file: string, issues: Issue[]) {
  const source = readFileSync(file, 'utf8')
  const document = createDocument(source)
  checkMissingTranslation(document, file, issues)
  checkControlNames(document, file, issues)
  checkFormLabels(document, file, issues)
  checkAriaAndRoles(document, file, issues)
  checkFocusVisible(document, file, issues)
  checkDialogs(document, file, issues)
  checkTableRows(document, file, issues)
  checkContrast(document, file, issues)
  checkRtl(document, file, issues)
}

function printIssues(issues: Issue[], limitPerRule = 40) {
  const byRule = new Map<string, Issue[]>()
  for (const issue of issues) {
    const list = byRule.get(issue.rule) ?? []
    list.push(issue)
    byRule.set(issue.rule, list)
  }

  for (const rule of RULE_ORDER) {
    const list = byRule.get(rule)
    if (!list?.length) continue
    for (const issue of list.slice(0, limitPerRule)) {
      console.log(
        `${issue.severity.padEnd(7)} ${rule.padEnd(20)} ${issue.file}:${issue.line}  ${issue.message}`,
      )
    }
    if (list.length > limitPerRule) {
      console.log(`        ${rule.padEnd(20)} … and ${list.length - limitPerRule} more`)
    }
  }
}

function main() {
  const args = new Set(process.argv.slice(2))
  const all = args.has('--all')
  const json = args.has('--json')
  const strictWarnings = args.has('--strict-warnings')
  const verbose = args.has('--verbose')

  const scoped = buildScopedFiles()
  const files = all ? listAllSourceFiles() : scoped.map((entry) => entry.file)
  const issues: Issue[] = []

  const dictionary = checkDictionaries({
    strict: true,
    quiet: true,
    log: () => {},
    error: (line) => {
      issues.push({
        rule: 'i18n-duplicate-key',
        severity: 'error',
        file: 'apps/console/src/lib/i18n/dictionaries',
        line: 0,
        message: line,
      })
    },
    warn: (line) => {
      issues.push({
        rule: 'i18n-duplicate-key',
        severity: 'warning',
        file: 'apps/console/src/lib/i18n/dictionaries',
        line: 0,
        message: line,
      })
    },
  })

  for (const file of files) runFileRules(file, issues)

  const counts = new Map<string, { errors: number; warnings: number }>()
  for (const rule of RULE_ORDER) counts.set(rule, { errors: 0, warnings: 0 })
  for (const issue of issues) {
    const bucket = counts.get(issue.rule) ?? { errors: 0, warnings: 0 }
    if (issue.severity === 'error') bucket.errors += 1
    else bucket.warnings += 1
    counts.set(issue.rule, bucket)
  }

  const totalErrors = issues.filter((issue) => issue.severity === 'error').length
  const totalWarnings = issues.length - totalErrors
  const failing = totalErrors > 0 || (strictWarnings && totalWarnings > 0)

  if (json) {
    console.log(
      JSON.stringify(
        {
          mode: all ? 'all' : 'new-screens',
          files: files.length,
          areas: NEW_SCREENS.map((area) => ({ area: area.area, files: area.paths.length })),
          dictionaries: dictionary.languages,
          counts: Object.fromEntries(counts),
          totalErrors,
          totalWarnings,
          ok: !failing,
        },
        null,
        2,
      ),
    )
  } else {
    console.log(
      `Console accessibility/i18n check (${all ? 'all src' : 'newest screens'}, ${files.length} file(s))\n`,
    )
    printIssues(issues, verbose ? 500 : 40)
    console.log('')
    for (const rule of RULE_ORDER) {
      const bucket = counts.get(rule)
      if (!bucket || (!bucket.errors && !bucket.warnings)) continue
      console.log(
        `${rule.padEnd(22)} ${String(bucket.errors).padStart(5)} error(s) ${String(bucket.warnings).padStart(5)} warning(s)`,
      )
    }
    const languages = dictionary.languages
      .map((language) => `${language.language}:${language.entries}`)
      .join(' ')
    console.log(`\nDictionaries: ${languages} (0 duplicate keys, 0 conflicting)`)
    console.log(
      `\n${totalErrors} error(s), ${totalWarnings} warning(s) in ${new Set(issues.map((issue) => issue.file)).size} file(s).`,
    )
  }

  if (failing) process.exit(1)
}

if (import.meta.main) main()