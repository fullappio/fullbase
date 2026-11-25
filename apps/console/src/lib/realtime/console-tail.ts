/**
 * Console live tail (`console.tail.<projectId>`).
 *
 * The worker accepts a tail only on an admin-mode console connection for the
 * connection's own project, authenticated by the console session cookie. A
 * browser cannot set `x-appwrite-mode` on a WebSocket upgrade, so the URL
 * carries `mode=admin`, which the worker reads as the same signal. The socket
 * never sends or reads a credential: the browser attaches the console session
 * cookie and the server decides whether the tail is authorized.
 *
 * A tail frame carries compact metadata only: the event name, its type and
 * action, the actor, the event timestamp, the resource id and the scope ids
 * encoded by the event name. The payload body is never sent, so no document
 * field, credential or session secret can appear in this UI.
 */

import { getActiveEnvironmentId } from '@/lib/active-environment'
import { getProjectApiEndpoint } from '@/lib/appwrite/sdk'

export const CONSOLE_TAIL_PREFIX = 'console.tail'
export const CONSOLE_TAIL_CHANNEL_EVENT = 'console.tail'
export const CONSOLE_TAIL_STATS_EVENT = 'console.tail.stats'
/** Newest events kept in memory. Older events are dropped as new ones arrive. */
export const CONSOLE_TAIL_MAX_EVENTS = 500
const HEARTBEAT_MS = 20_000
const SUBSCRIPTION_ID = 'tail'

export type ConsoleTailSeverity = 'info' | 'warning' | 'error' | 'critical'

export type ConsoleTailEvent = {
  /** Client-only key; compact metadata has no unique event id. */
  id: string
  event: string
  type: string
  action: string | null
  userId: string | null
  timestamp: string | null
  resourceId: string | null
  /** Scope ids encoded by the event name (`databaseId`, `bucketId`, ...). */
  scope: Record<string, string>
  severity: ConsoleTailSeverity
}

export type ConsoleTailStats = {
  delivered: number
  dropped: number
}

export type ConsoleTailError = {
  code?: number
  message: string
  /** True when the server closed the tail because access was lost. */
  revoked: boolean
}

export type ConsoleTailSessionCallbacks = {
  onConnected: () => void
  onEvents: (events: ConsoleTailEvent[]) => void
  onStats: (stats: ConsoleTailStats) => void
  onError: (error: ConsoleTailError) => void
  onClose: (info: { code: number; reason: string; revoked: boolean }) => void
}

export type ConsoleTailSession = {
  close: () => void
}

const METADATA_KEYS = new Set([
  'event',
  'type',
  'action',
  'userId',
  'timestamp',
  'resourceId',
  'severity',
])

const SEVERITIES = new Set<ConsoleTailSeverity>([
  'info',
  'warning',
  'error',
  'critical',
])

let nextEventId = 0

/** The channel a console tail subscribes to for `projectId`. */
export function consoleTailChannel(projectId: string): string {
  return `${CONSOLE_TAIL_PREFIX}.${projectId}`
}

/**
 * Realtime URL for the tail. `mode=admin` is required: the worker refuses a
 * tail on an ordinary project connection.
 */
export function getConsoleTailWebSocketUrl(projectId: string): string {
  const endpoint = getProjectApiEndpoint(projectId)
    .replace(/^https:\/\//, 'wss://')
    .replace(/^http:\/\//, 'ws://')
  const params = new URLSearchParams({ project: projectId, mode: 'admin' })
  const environment = getActiveEnvironmentId(projectId)
  if (environment) {
    params.set('environment', environment)
  }
  return `${endpoint}/realtime?${params.toString()}`
}

/**
 * Severity for one compact event. The worker's metadata has no severity
 * field, so the UI classifies the event from its name and action and keeps an
 * explicit `severity` when a future producer adds one.
 */
export function tailSeverity(
  event: string,
  type: string,
  action: string | null,
): ConsoleTailSeverity {
  const name = `${type}.${event}`.toLowerCase()
  if (
    name.includes('.error') ||
    name.includes('.failed') ||
    name.includes('.failure') ||
    name.includes('.exception')
  ) {
    return 'error'
  }
  if (name.includes('.critical')) {
    return 'critical'
  }
  if (action === 'delete' || action === 'cancel') {
    return 'warning'
  }
  return 'info'
}

function optionalString(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 ? value : null
}

function severityOf(record: Record<string, unknown>): ConsoleTailSeverity {
  const explicit = record.severity
  if (typeof explicit === 'string' && SEVERITIES.has(explicit as ConsoleTailSeverity)) {
    return explicit as ConsoleTailSeverity
  }
  return tailSeverity(
    String(record.event ?? ''),
    String(record.type ?? ''),
    optionalString(record.action),
  )
}

/** Parse one metadata row from a `console.tail` frame. */
export function parseConsoleTailEvent(value: unknown): ConsoleTailEvent | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    return null
  }

  const record = value as Record<string, unknown>
  const event = optionalString(record.event)
  if (!event) {
    return null
  }

  const type = optionalString(record.type) ?? event.split('.')[0] ?? 'unknown'
  const action = optionalString(record.action)
  const scope: Record<string, string> = {}
  for (const [key, entry] of Object.entries(record)) {
    if (METADATA_KEYS.has(key)) continue
    if (typeof entry === 'string' && entry.length > 0) {
      scope[key] = entry
    }
  }

  return {
    id: `tail-${++nextEventId}`,
    event,
    type,
    action,
    userId: optionalString(record.userId),
    timestamp: optionalString(record.timestamp),
    resourceId: optionalString(record.resourceId),
    scope,
    severity: severityOf(record),
  }
}

/** Parse a `console.tail.stats` counter frame. */
export function parseConsoleTailStats(value: unknown): ConsoleTailStats | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    return null
  }
  const record = value as Record<string, unknown>
  const delivered = Number(record.delivered)
  const dropped = Number(record.dropped)
  if (!Number.isFinite(delivered) && !Number.isFinite(dropped)) {
    return null
  }
  return {
    delivered: Number.isFinite(delivered) && delivered > 0 ? delivered : 0,
    dropped: Number.isFinite(dropped) && dropped > 0 ? dropped : 0,
  }
}

export type ConsoleTailFilter = {
  /** `*` shows every family. */
  family: string
  /** `*` shows every severity. */
  severity: ConsoleTailSeverity | '*'
}

export function matchesConsoleTailFilter(
  event: ConsoleTailEvent,
  filter: ConsoleTailFilter,
): boolean {
  if (filter.family !== '*' && event.type !== filter.family) {
    return false
  }
  if (filter.severity !== '*' && event.severity !== filter.severity) {
    return false
  }
  return true
}

function isRevokedCode(code: unknown): boolean {
  return code === 401 || code === 403 || code === 1008
}

function errorMessage(value: unknown, fallback: string): string {
  if (value && typeof value === 'object') {
    const message = (value as Record<string, unknown>).message
    if (typeof message === 'string' && message.length > 0) {
      return message
    }
  }
  return fallback
}

/**
 * Open one tail socket. The caller owns reconnects: a revoked close is final,
 * an ordinary close is the signal to connect again.
 */
export function createConsoleTailSession(
  projectId: string,
  callbacks: ConsoleTailSessionCallbacks,
): ConsoleTailSession {
  const channel = consoleTailChannel(projectId)
  let socket: WebSocket
  try {
    socket = new WebSocket(getConsoleTailWebSocketUrl(projectId))
  } catch {
    callbacks.onError({
      message: 'The live tail could not open a WebSocket connection.',
      revoked: false,
    })
    callbacks.onClose({ code: 1006, reason: 'Connection failed', revoked: false })
    return { close: () => {} }
  }

  let closed = false
  let revoked = false
  let appConnected = false
  let heartbeat: ReturnType<typeof setInterval> | undefined

  const stopHeartbeat = () => {
    if (heartbeat) {
      clearInterval(heartbeat)
      heartbeat = undefined
    }
  }

  const close = () => {
    if (closed) return
    closed = true
    stopHeartbeat()
    socket.close(1000, 'Client disconnected')
  }

  socket.addEventListener('open', () => {
    // The worker accepts `subscribe` only after its application-level
    // `connected` frame, so the subscription goes out from that handler.
  })

  socket.addEventListener('message', (event) => {
    let frame: Record<string, unknown>
    try {
      const parsed: unknown = JSON.parse(String(event.data))
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return
      frame = parsed as Record<string, unknown>
    } catch {
      return
    }

    const type = typeof frame.type === 'string' ? frame.type : ''
    if (type === 'connected') {
      if (appConnected) return
      appConnected = true
      socket.send(
        JSON.stringify({
          type: 'subscribe',
          data: [{ subscriptionId: SUBSCRIPTION_ID, channels: [channel] }],
        }),
      )
      heartbeat = setInterval(() => {
        if (socket.readyState === WebSocket.OPEN) {
          socket.send(JSON.stringify({ type: 'ping' }))
        }
      }, HEARTBEAT_MS)
      callbacks.onConnected()
      return
    }

    if (type === 'event') {
      const data =
        frame.data && typeof frame.data === 'object'
          ? (frame.data as Record<string, unknown>)
          : null
      if (!data) return
      const events = Array.isArray(data.events)
        ? data.events.filter((entry): entry is string => typeof entry === 'string')
        : []
      const payload = data.payload

      if (events.includes(CONSOLE_TAIL_STATS_EVENT)) {
        const stats = parseConsoleTailStats(
          Array.isArray(payload) ? payload[0] : payload,
        )
        if (stats) callbacks.onStats(stats)
        return
      }

      if (events.includes(CONSOLE_TAIL_CHANNEL_EVENT)) {
        const rows = Array.isArray(payload) ? payload : [payload]
        const parsed = rows
          .map(parseConsoleTailEvent)
          .filter((entry): entry is ConsoleTailEvent => entry !== null)
        if (parsed.length > 0) callbacks.onEvents(parsed)
      }
      return
    }

    if (type === 'error') {
      const code =
        dataCode(frame.data) ?? undefined
      revoked = isRevokedCode(code)
      callbacks.onError({
        code,
        message: errorMessage(frame.data, 'The live tail stopped.'),
        revoked,
      })
      if (revoked) {
        // The server closes a revoked socket itself; make sure the UI does not
        // wait for a close event that never arrives.
        close()
      }
    }
  })

  socket.addEventListener('close', (event) => {
    stopHeartbeat()
    if (closed) return
    closed = true
    callbacks.onClose({
      code: event.code,
      reason: event.reason,
      revoked: revoked || isRevokedCode(event.code),
    })
  })

  socket.addEventListener('error', () => {
    if (closed) return
    callbacks.onError({
      message: 'The live tail lost its WebSocket connection.',
      revoked: false,
    })
  })

  return { close }
}

function dataCode(value: unknown): number | null {
  if (!value || typeof value !== 'object') return null
  const code = (value as Record<string, unknown>).code
  return typeof code === 'number' && Number.isFinite(code) ? code : null
}