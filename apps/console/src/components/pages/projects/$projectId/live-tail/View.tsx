import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { format } from 'date-fns'
import {
  Loader2,
  Pause,
  Play,
  Plug,
  Radio,
  RotateCcw,
  ShieldAlert,
  Trash2,
  Unplug,
} from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import { CopyableId } from '@/components/global/shared/CopyableId'
import { EmptyState } from '@/components/global/shared/EmptyState'
import {
  CONSOLE_TAIL_MAX_EVENTS,
  consoleTailChannel,
  createConsoleTailSession,
  matchesConsoleTailFilter,
  type ConsoleTailEvent,
  type ConsoleTailSeverity,
  type ConsoleTailSession,
  type ConsoleTailStats,
} from '@/lib/realtime/console-tail'
import { useT } from '@/lib/i18n/translate'
import { cn } from '@/lib/utils'
import { ServiceHeader } from '../shared/ServiceHeader'

type TailConnection =
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'revoked'
  | 'error'
  | 'disconnected'

const MAX_RECONNECT_ATTEMPTS = 4
const SEVERITY_OPTIONS: ConsoleTailSeverity[] = [
  'info',
  'warning',
  'error',
  'critical',
]

function severityLabel(severity: ConsoleTailSeverity): string {
  switch (severity) {
    case 'info':
      return 'Info'
    case 'warning':
      return 'Warning'
    case 'error':
      return 'Error'
    case 'critical':
      return 'Critical'
  }
}

function severityVariant(
  severity: ConsoleTailSeverity,
): 'info' | 'warning' | 'error' | 'outline' {
  switch (severity) {
    case 'warning':
      return 'warning'
    case 'error':
    case 'critical':
      return 'error'
    case 'info':
      return 'info'
    default:
      return 'outline'
  }
}

function statusVariant(
  connection: TailConnection,
  paused: boolean,
): 'success' | 'pending' | 'error' | 'inactive' | 'outline' {
  if (paused && connection === 'connected') return 'outline'
  switch (connection) {
    case 'connected':
      return 'success'
    case 'connecting':
    case 'reconnecting':
      return 'pending'
    case 'revoked':
    case 'error':
      return 'error'
    default:
      return 'inactive'
  }
}

function statusLabel(connection: TailConnection, paused: boolean): string {
  if (paused && connection === 'connected') return 'Paused'
  switch (connection) {
    case 'connecting':
      return 'Connecting'
    case 'connected':
      return 'Connected'
    case 'reconnecting':
      return 'Reconnecting'
    case 'revoked':
      return 'Access revoked'
    case 'error':
      return 'Connection failed'
    default:
      return 'Disconnected'
  }
}

function formatTailTime(timestamp: string | null): string {
  if (!timestamp) return '-'
  const date = new Date(timestamp)
  if (Number.isNaN(date.getTime())) return timestamp
  return format(date, 'HH:mm:ss.SSS')
}

function isShellActive(connection: TailConnection): boolean {
  return (
    connection === 'connecting' ||
    connection === 'connected' ||
    connection === 'reconnecting'
  )
}

export function View({ projectId }: { projectId: string }) {
  const t = useT()
  const channel = consoleTailChannel(projectId)

  const [connection, setConnection] = useState<TailConnection>('connecting')
  const [paused, setPaused] = useState(false)
  const [events, setEvents] = useState<ConsoleTailEvent[]>([])
  const [family, setFamily] = useState('*')
  const [severity, setSeverity] = useState<ConsoleTailSeverity | '*'>('*')
  const [stats, setStats] = useState<ConsoleTailStats>({
    delivered: 0,
    dropped: 0,
  })
  const [pausedEvents, setPausedEvents] = useState(0)
  const [errorMessage, setErrorMessage] = useState<string | null>(null)
  const [reconnectAttempt, setReconnectAttempt] = useState(0)

  const sessionRef = useRef<ConsoleTailSession | null>(null)
  const generationRef = useRef(0)
  const reconnectTimerRef = useRef<number | null>(null)
  const reconnectAttemptRef = useRef(0)
  const pausedRef = useRef(false)
  const pausedEventsRef = useRef(0)
  const revokedRef = useRef(false)
  const connectRef = useRef<(options?: { preserveAttempts?: boolean }) => void>(
    () => {},
  )

  const clearReconnectTimer = useCallback(() => {
    if (reconnectTimerRef.current !== null) {
      window.clearTimeout(reconnectTimerRef.current)
      reconnectTimerRef.current = null
    }
  }, [])

  const connect = useCallback(
    (options?: { preserveAttempts?: boolean }) => {
      if (!projectId) return
      const generation = ++generationRef.current
      clearReconnectTimer()
      sessionRef.current?.close()
      sessionRef.current = null

      revokedRef.current = false
      if (!options?.preserveAttempts) {
        reconnectAttemptRef.current = 0
        setReconnectAttempt(0)
      }
      setErrorMessage(null)
      setConnection(options?.preserveAttempts ? 'reconnecting' : 'connecting')

      const session = createConsoleTailSession(projectId, {
        onConnected: () => {
          if (generation !== generationRef.current) return
          reconnectAttemptRef.current = 0
          setReconnectAttempt(0)
          setErrorMessage(null)
          setConnection('connected')
        },
        onEvents: (incoming) => {
          if (generation !== generationRef.current) return
          if (pausedRef.current) {
            pausedEventsRef.current += incoming.length
            setPausedEvents(pausedEventsRef.current)
            return
          }
          setEvents((current) =>
            [...incoming]
              .reverse()
              .concat(current)
              .slice(0, CONSOLE_TAIL_MAX_EVENTS),
          )
        },
        onStats: (next) => {
          if (generation !== generationRef.current) return
          setStats((current) => ({
            delivered: current.delivered + next.delivered,
            dropped: current.dropped + next.dropped,
          }))
        },
        onError: (error) => {
          if (generation !== generationRef.current) return
          setErrorMessage(error.message)
          if (error.revoked) {
            revokedRef.current = true
            setConnection('revoked')
          }
        },
        onClose: (info) => {
          if (generation !== generationRef.current) return
          sessionRef.current = null
          if (revokedRef.current || info.revoked) {
            setConnection('revoked')
            return
          }

          const attempt = reconnectAttemptRef.current
          if (attempt >= MAX_RECONNECT_ATTEMPTS) {
            setConnection('error')
            return
          }

          reconnectAttemptRef.current = attempt + 1
          setReconnectAttempt(attempt + 1)
          setConnection('reconnecting')
          const delay = Math.min(1000 * 2 ** attempt, 8000)
          reconnectTimerRef.current = window.setTimeout(() => {
            if (generation === generationRef.current) {
              connectRef.current({ preserveAttempts: true })
            }
          }, delay)
        },
      })

      sessionRef.current = session
    },
    [clearReconnectTimer, projectId],
  )

  connectRef.current = connect

  useEffect(() => {
    connect()
    return () => {
      generationRef.current += 1
      clearReconnectTimer()
      sessionRef.current?.close()
      sessionRef.current = null
    }
  }, [clearReconnectTimer, connect])

  const disconnect = useCallback(() => {
    generationRef.current += 1
    clearReconnectTimer()
    sessionRef.current?.close()
    sessionRef.current = null
    revokedRef.current = false
    pausedRef.current = false
    pausedEventsRef.current = 0
    setPaused(false)
    setPausedEvents(0)
    setConnection('disconnected')
  }, [clearReconnectTimer])

  const togglePause = useCallback(() => {
    if (pausedRef.current) {
      pausedRef.current = false
      pausedEventsRef.current = 0
      setPaused(false)
      setPausedEvents(0)
      return
    }
    pausedRef.current = true
    pausedEventsRef.current = 0
    setPaused(true)
    setPausedEvents(0)
  }, [])

  const clear = useCallback(() => {
    setEvents([])
    setStats({ delivered: 0, dropped: 0 })
    setFamily('*')
    setSeverity('*')
    pausedEventsRef.current = 0
    setPausedEvents(0)
  }, [])

  const families = useMemo(() => {
    const values = new Set(events.map((event) => event.type))
    if (family !== '*') values.add(family)
    return Array.from(values).sort()
  }, [events, family])

  const filteredEvents = useMemo(
    () => events.filter((event) => matchesConsoleTailFilter(event, { family, severity })),
    [events, family, severity],
  )

  const hasFilters = family !== '*' || severity !== '*'
  const shellActive = isShellActive(connection)
  const isPaused = paused && connection === 'connected'

  const alert =
    connection === 'revoked' ? (
      <Alert variant="destructive">
        <ShieldAlert />
        <AlertTitle>{t('Live tail stopped')}</AlertTitle>
        <AlertDescription>
          <p>
            {t(
              'Your console session or project access was revoked. Reload the page to sign in again, then reconnect.',
            )}
          </p>
          {errorMessage ? (
            <p className="font-mono text-[12px]">{errorMessage}</p>
          ) : null}
        </AlertDescription>
      </Alert>
    ) : connection === 'error' ? (
      <Alert>
        <ShieldAlert />
        <AlertTitle>{t('Connection failed')}</AlertTitle>
        <AlertDescription>
          <p>
            {errorMessage ||
              t('The live tail could not reconnect. Try again in a moment.')}
          </p>
        </AlertDescription>
      </Alert>
    ) : null

  return (
    <div className="flex h-full min-h-0 flex-col">
      <ServiceHeader
        title={t('Live tail')}
        titleRightContent={
          <Badge
            variant={statusVariant(connection, isPaused)}
            className="gap-1.5"
          >
            {connection === 'connecting' || connection === 'reconnecting' ? (
              <Loader2 className="h-3 w-3 animate-spin" aria-hidden />
            ) : (
              <span
                className={cn(
                  'h-1.5 w-1.5 rounded-full',
                  connection === 'connected' && 'bg-emerald-500',
                  connection === 'revoked' && 'bg-red-500',
                  connection === 'error' && 'bg-red-500',
                  connection === 'disconnected' && 'bg-muted-foreground/50',
                )}
                aria-hidden
              />
            )}
            {t(statusLabel(connection, isPaused))}
            {connection === 'reconnecting' && reconnectAttempt > 0
              ? ` (${reconnectAttempt})`
              : ''}
          </Badge>
        }
        hideToolbar
        fullWidth
        contentAfterBorder={
          <div className="flex flex-col gap-3 border-b border-border px-4 py-3 sm:flex-row sm:items-center sm:justify-between sm:px-6">
            <div className="flex min-w-0 flex-col gap-1">
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <code className="truncate font-mono text-[12px] text-foreground/90">
                  {channel}
                </code>
                <Badge variant="outline" className="text-[10px]">
                  {events.length}/{CONSOLE_TAIL_MAX_EVENTS}
                </Badge>
                {hasFilters ? (
                  <Badge variant="outline" className="text-[10px]">
                    {filteredEvents.length}/{events.length}
                  </Badge>
                ) : null}
                {stats.dropped > 0 ? (
                  <Badge variant="warning" className="text-[10px]">
                    {t('Dropped')}: {stats.dropped}
                  </Badge>
                ) : null}
                {isPaused && pausedEvents > 0 ? (
                  <Badge variant="outline" className="text-[10px]">
                    {pausedEvents} {t('events received while paused')}
                  </Badge>
                ) : null}
              </div>
              <p className="truncate text-[12px] text-muted-foreground">
                {t(
                  'Compact event metadata only. Payload bodies are never shown, and the newest 500 events are kept.',
                )}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Select value={family} onValueChange={setFamily}>
                <SelectTrigger
                  size="sm"
                  className="h-8 min-w-[132px] text-[13px]"
                  aria-label={t('Family')}
                >
                  <SelectValue placeholder={t('All families')} />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="*">{t('All families')}</SelectItem>
                  {families.map((value) => (
                    <SelectItem key={value} value={value}>
                      {value}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>

              <Select
                value={severity}
                onValueChange={(value) =>
                  setSeverity(value as ConsoleTailSeverity | '*')
                }
              >
                <SelectTrigger
                  size="sm"
                  className="h-8 min-w-[132px] text-[13px]"
                  aria-label={t('Severity')}
                >
                  <SelectValue placeholder={t('All severities')} />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="*">{t('All severities')}</SelectItem>
                  {SEVERITY_OPTIONS.map((value) => (
                    <SelectItem key={value} value={value}>
                      {t(severityLabel(value))}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>

              <Button
                variant="outline"
                size="sm"
                onClick={togglePause}
                disabled={connection !== 'connected'}
              >
                {isPaused ? (
                  <Play className="h-3.5 w-3.5" />
                ) : (
                  <Pause className="h-3.5 w-3.5" />
                )}
                {isPaused ? t('Resume') : t('Pause')}
              </Button>

              <Button
                variant="outline"
                size="sm"
                onClick={clear}
                disabled={events.length === 0}
              >
                <Trash2 className="h-3.5 w-3.5" />
                {t('Clear')}
              </Button>

              {shellActive ? (
                <Button variant="outline" size="sm" onClick={disconnect}>
                  <Unplug className="h-3.5 w-3.5" />
                  {t('Disconnect')}
                </Button>
              ) : connection === 'revoked' || connection === 'error' ? (
                <Button size="sm" onClick={() => connect()}>
                  <RotateCcw className="h-3.5 w-3.5" />
                  {t('Reconnect')}
                </Button>
              ) : (
                <Button size="sm" onClick={() => connect()}>
                  <Plug className="h-3.5 w-3.5" />
                  {t('Connect')}
                </Button>
              )}
            </div>
          </div>
        }
      />

      <div className="min-h-0 flex-1 overflow-y-auto">
        {alert ? <div className="px-4 pt-4 sm:px-6">{alert}</div> : null}

        {filteredEvents.length === 0 ? (
          <div className="flex min-h-[280px] items-center justify-center px-4 py-12 sm:px-6">
            <EmptyState
              icon={connection === 'revoked' ? ShieldAlert : Radio}
              title={
                isPaused
                  ? t('Live tail paused')
                  : hasFilters
                    ? t('No events match your filters.')
                    : connection === 'connecting'
                      ? t('Connecting')
                      : connection === 'revoked'
                        ? t('Live tail stopped')
                        : connection === 'reconnecting'
                          ? t('Reconnecting')
                          : connection === 'error'
                            ? t('Connection failed')
                            : connection === 'disconnected'
                              ? t('Disconnected')
                              : t('Waiting for events')
              }
              description={
                isPaused
                  ? t(
                      'Incoming events are skipped while paused. Resume to stream new events.',
                    )
                  : hasFilters
                    ? t('Change a filter or clear it to see more events.')
                    : connection === 'connecting'
                      ? t('Opening the console tail channel...')
                      : connection === 'revoked'
                        ? t('Reload the page to sign in again.')
                        : connection === 'reconnecting'
                          ? t('The live tail is trying to reconnect.')
                          : connection === 'error'
                            ? t('Try connecting again in a moment.')
                            : connection === 'disconnected'
                              ? t('Connect to start streaming project events.')
                              : t(
                                  'Project events appear here as they are published.',
                                )
              }
            />
          </div>
        ) : (
          <Table withScrollContainer={false}>
            <TableHeader className="sticky top-0 z-10 bg-background">
              <TableRow className="border-b border-border hover:bg-transparent">
                <TableHead className="w-[112px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground ps-6 sm:ps-8">
                  {t('Time')}
                </TableHead>
                <TableHead className="w-[104px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('Severity')}
                </TableHead>
                <TableHead className="w-[128px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('Family')}
                </TableHead>
                <TableHead className="min-w-[280px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('Event')}
                </TableHead>
                <TableHead className="w-[220px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('Resource')}
                </TableHead>
                <TableHead className="w-[180px] px-4 py-3 text-[12px] font-semibold uppercase tracking-wider text-muted-foreground">
                  {t('Actor')}
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {filteredEvents.map((event) => (
                <TableRow key={event.id}>
                  <TableCell className="px-4 py-2.5 ps-6 font-mono text-[12px] tabular-nums text-muted-foreground sm:ps-8">
                    <span title={event.timestamp ?? undefined}>
                      {formatTailTime(event.timestamp)}
                    </span>
                  </TableCell>
                  <TableCell className="px-4 py-2.5">
                    <Badge
                      variant={severityVariant(event.severity)}
                      className="text-[10px]"
                    >
                      {t(severityLabel(event.severity))}
                    </Badge>
                  </TableCell>
                  <TableCell className="px-4 py-2.5">
                    <Badge variant="outline" className="font-mono text-[10px]">
                      {event.type}
                    </Badge>
                  </TableCell>
                  <TableCell className="px-4 py-2.5">
                    <div className="flex min-w-0 items-center gap-2">
                      <code
                        className="truncate font-mono text-[12px] text-foreground"
                        title={event.event}
                      >
                        {event.event}
                      </code>
                      {event.action ? (
                        <Badge variant="outline" className="text-[10px]">
                          {event.action}
                        </Badge>
                      ) : null}
                    </div>
                  </TableCell>
                  <TableCell className="px-4 py-2.5">
                    {event.resourceId ? (
                      <CopyableId
                        id={event.resourceId}
                        size="sm"
                        variant="inline"
                        maxWidth={160}
                      />
                    ) : (
                      <span className="text-[12px] text-muted-foreground">-</span>
                    )}
                    {Object.keys(event.scope).length > 0 ? (
                      <p
                        className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground"
                        title={Object.entries(event.scope)
                          .map(([key, value]) => `${key}: ${value}`)
                          .join(', ')}
                      >
                        {Object.entries(event.scope)
                          .map(([key, value]) => `${key}: ${value}`)
                          .join(', ')}
                      </p>
                    ) : null}
                  </TableCell>
                  <TableCell className="px-4 py-2.5">
                    {event.userId ? (
                      <CopyableId
                        id={event.userId}
                        size="sm"
                        variant="inline"
                        maxWidth={150}
                      />
                    ) : (
                      <span className="text-[12px] text-muted-foreground">-</span>
                    )}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </div>
    </div>
  )
}