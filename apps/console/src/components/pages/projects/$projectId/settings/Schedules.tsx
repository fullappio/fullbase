import { useMemo, useState } from 'react'
import {
  CalendarClock,
  FileJson,
  Info,
  Pencil,
  Plus,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import type { Models } from '@appwrite.io/console'
import { useProjectFunctions } from '@/lib/react-query/hooks'
import {
  useCreateSchedule,
  useSchedule,
  useSchedules,
} from '@/lib/react-query/hooks'
import { useT } from '@/lib/i18n/translate'
import { getErrorMessage } from '@/lib/utils/error-formatting'
import { DateTooltip } from '@/components/global/shared/DateTooltip'
import { EmptyState } from '@/components/global/shared/EmptyState'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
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
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from '@/components/ui/tooltip'

const HEAD_CLASS_NAME =
  'px-4 py-3 text-[12px] font-semibold text-muted-foreground uppercase tracking-wider'

const RESOURCE_TYPES = ['function', 'execution', 'message'] as const
type ResourceType = (typeof RESOURCE_TYPES)[number]

interface SchedulesProps {
  projectId: string
  searchValue?: string
}

export function Schedules({ projectId, searchValue = '' }: SchedulesProps) {
  const t = useT()
  const { schedules, isLoading, error, refetch } = useSchedules(projectId)
  const [createOpen, setCreateOpen] = useState(false)
  const [detailsId, setDetailsId] = useState<string | null>(null)

  const query = searchValue.trim().toLowerCase()
  const filtered = useMemo(
    () =>
      schedules.filter((schedule) =>
        [
          schedule.$id,
          schedule.resourceId,
          schedule.resourceType,
          schedule.schedule,
        ]
          .filter(Boolean)
          .some((value) => String(value).toLowerCase().includes(query)),
      ),
    [schedules, query],
  )

  return (
    <div className="mx-auto w-full max-w-7xl space-y-6 px-4 py-4 sm:px-6">
      <Alert>
        <Info className="h-4 w-4" />
        <AlertTitle className="text-[13px] font-medium">
          {t('Schedules are create-only on this server')}
        </AlertTitle>
        <AlertDescription className="text-[13px]">
          {t(
            'This Worker implements list, create and get for project schedules. PATCH and DELETE /v1/projects/:projectId/schedules/:scheduleId are not implemented, so update and delete are disabled. Create a new schedule instead.',
          )}
        </AlertDescription>
      </Alert>

      <div className="overflow-hidden rounded-xl border border-border bg-card/50">
        <div className="flex flex-col gap-4 px-6 py-4 sm:flex-row sm:items-start sm:justify-between">
          <div className="flex gap-3">
            <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-muted">
              <CalendarClock className="h-4 w-4 text-muted-foreground" />
            </div>
            <div>
              <h3 className="text-[15px] font-semibold text-foreground">
                {t('Schedules')}
              </h3>
              <p className="mt-1 max-w-xl text-[13px] text-muted-foreground">
                {t(
                  'Run a function on a cron expression or an interval, or schedule an existing execution or message. Schedules are stored per project.',
                )}
              </p>
            </div>
          </div>
          <Button
            size="sm"
            className="h-9 shrink-0 text-[13px]"
            onClick={() => setCreateOpen(true)}
          >
            <Plus className="me-1.5 h-3.5 w-3.5" />
            {t('Create schedule')}
          </Button>
        </div>
        <div className="border-t border-border" />

        {isLoading ? (
          <div className="px-6 py-8 text-center text-[13px] text-muted-foreground">
            {t('Loading schedules...')}
          </div>
        ) : error ? (
          <div className="space-y-3 px-6 py-6">
            <p className="text-[13px] text-muted-foreground">
              {getErrorMessage(error, t('Failed to load schedules'))}
            </p>
            <Button
              variant="outline"
              size="sm"
              className="h-8 text-[12px]"
              onClick={() => void refetch()}
            >
              {t('Try again')}
            </Button>
          </div>
        ) : filtered.length === 0 ? (
          <div className="px-6 py-6">
            <EmptyState
              icon={CalendarClock}
              title={
                query
                  ? t('No schedules match your search')
                  : t('No schedules yet')
              }
              description={
                query
                  ? t('Try a different search term.')
                  : t('Create a schedule to run a function on a timer.')
              }
              isEmpty
              variant="default"
              className="py-2"
            />
          </div>
        ) : (
          <Table>
            <TableHeader>
              <TableRow className="hover:bg-transparent border-b border-border">
                <TableHead className={HEAD_CLASS_NAME}>
                  {t('Resource')}
                </TableHead>
                <TableHead className={HEAD_CLASS_NAME}>{t('Trigger')}</TableHead>
                <TableHead className={HEAD_CLASS_NAME}>{t('Status')}</TableHead>
                <TableHead className={HEAD_CLASS_NAME}>{t('Created')}</TableHead>
                <TableHead className={`${HEAD_CLASS_NAME} w-[64px]`} />
              </TableRow>
            </TableHeader>
            <TableBody>
              {filtered.map((schedule) => (
                <TableRow key={schedule.$id}>
                  <TableCell className="px-4 py-3">
                    <div className="flex flex-col gap-1">
                      <Badge
                        variant="info"
                        className="w-fit text-[10px] shrink-0"
                      >
                        {schedule.resourceType}
                      </Badge>
                      <span className="font-mono text-[12px] text-muted-foreground">
                        {schedule.resourceId}
                      </span>
                    </div>
                  </TableCell>
                  <TableCell className="px-4 py-3 text-[13px]">
                    {schedule.interval
                      ? `${schedule.interval} ${t('minutes')}`
                      : schedule.schedule || '-'}
                  </TableCell>
                  <TableCell className="px-4 py-3">
                    <Badge
                      variant={schedule.active ? 'success' : 'warning'}
                      className="text-[10px] shrink-0"
                    >
                      {schedule.active ? t('Active') : t('Paused')}
                    </Badge>
                  </TableCell>
                  <TableCell className="px-4 py-3 text-[13px]">
                    <DateTooltip date={schedule.$createdAt} />
                  </TableCell>
                  <TableCell className="px-4 py-3 text-end">
                    <Button
                      variant="ghost"
                      size="sm"
                      className="h-8 w-8 p-0"
                      title={t('View details')}
                      onClick={() => setDetailsId(schedule.$id)}
                    >
                      <FileJson className="h-4 w-4" />
                    </Button>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </div>

      {createOpen ? (
        <CreateSchedule
          projectId={projectId}
          open={createOpen}
          onOpenChange={setCreateOpen}
        />
      ) : null}

      {detailsId ? (
        <ScheduleDetails
          projectId={projectId}
          scheduleId={detailsId}
          onOpenChange={(open) => {
            if (!open) setDetailsId(null)
          }}
        />
      ) : null}
    </div>
  )
}

interface CreateScheduleProps {
  projectId: string
  open: boolean
  onOpenChange: (open: boolean) => void
}

function CreateSchedule({ projectId, open, onOpenChange }: CreateScheduleProps) {
  const t = useT()
  const createMutation = useCreateSchedule(projectId)
  const [resourceType, setResourceType] = useState<ResourceType>('function')
  const [resourceId, setResourceId] = useState('')
  const [trigger, setTrigger] = useState<'cron' | 'interval'>('cron')
  const [cron, setCron] = useState('')
  const [interval, setInterval] = useState('60')
  const [active, setActive] = useState(true)
  const [data, setData] = useState('')
  const [formError, setFormError] = useState('')

  // Only mounted while the dialog is open, so the function list loads on demand
  const { functions, isLoading: functionsLoading } = useProjectFunctions(
    projectId,
    0,
    100,
  )

  const reset = () => {
    setResourceType('function')
    setResourceId('')
    setTrigger('cron')
    setCron('')
    setInterval('60')
    setActive(true)
    setData('')
    setFormError('')
  }

  const handleOpenChange = (next: boolean) => {
    if (createMutation.isPending) return
    if (!next) reset()
    onOpenChange(next)
  }

  const handleSubmit = async () => {
    setFormError('')
    const trimmedResourceId = resourceId.trim()
    if (!trimmedResourceId) {
      setFormError(t('Select or enter a resource ID.'))
      return
    }
    if (trigger === 'cron' && !cron.trim()) {
      setFormError(t('Enter a cron expression.'))
      return
    }
    if (trigger === 'interval' && resourceType !== 'function') {
      setFormError(t('Only function schedules support an interval.'))
      return
    }
    const minutes = Number(interval)
    if (trigger === 'interval' && (!Number.isInteger(minutes) || minutes < 1)) {
      setFormError(t('Enter an interval of at least one minute.'))
      return
    }
    if (data.trim()) {
      try {
        JSON.parse(data)
      } catch {
        setFormError(t('Schedule data must be valid JSON.'))
        return
      }
    }

    try {
      await createMutation.mutateAsync({
        resourceType,
        resourceId: trimmedResourceId,
        schedule: trigger === 'cron' ? cron.trim() : undefined,
        interval: trigger === 'interval' ? minutes : 0,
        active,
        data: data.trim() || undefined,
      })
      toast.success(t('Schedule created'))
      handleOpenChange(false)
    } catch (error) {
      setFormError(
        getErrorMessage(error, t('Failed to create the schedule')),
      )
    }
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-lg p-0">
        <DialogHeader className="px-6 pt-6 pb-4 text-start">
          <DialogTitle>{t('Create schedule')}</DialogTitle>
          <DialogDescription className="text-[13px] mt-2">
            {t(
              'Set a cron expression, or an interval for a function. The resource must already exist in this project.',
            )}
          </DialogDescription>
        </DialogHeader>
        <div className="border-t border-border" />
        <div className="space-y-4 px-6 py-4">
          <div className="space-y-2">
            <Label htmlFor="schedule-resource-type">
              {t('Resource type')}
            </Label>
            <Select
              value={resourceType}
              onValueChange={(value) => {
                setResourceType(value as ResourceType)
                setResourceId('')
                if (value !== 'function') setTrigger('cron')
              }}
              disabled={createMutation.isPending}
            >
              <SelectTrigger id="schedule-resource-type" className="h-9">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="function">{t('Function')}</SelectItem>
                <SelectItem value="execution">{t('Execution')}</SelectItem>
                <SelectItem value="message">{t('Message')}</SelectItem>
              </SelectContent>
            </Select>
          </div>

          <div className="space-y-2">
            <Label htmlFor="schedule-resource-id">{t('Resource ID')}</Label>
            {resourceType === 'function' ? (
              <Select
                value={resourceId}
                onValueChange={setResourceId}
                disabled={createMutation.isPending || functionsLoading}
              >
                <SelectTrigger id="schedule-resource-id" className="h-9">
                  <SelectValue
                    placeholder={
                      functionsLoading
                        ? t('Loading functions...')
                        : functions.length === 0
                          ? t('No functions in this project')
                          : t('Select a function')
                    }
                  />
                </SelectTrigger>
                <SelectContent>
                  {functions.map((fn) => (
                    <SelectItem key={fn.$id} value={fn.$id}>
                      {fn.name} ({fn.$id})
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            ) : (
              <Input
                id="schedule-resource-id"
                value={resourceId}
                onChange={(event) => setResourceId(event.target.value)}
                placeholder={
                  resourceType === 'execution'
                    ? t('Execution ID')
                    : t('Message ID')
                }
                disabled={createMutation.isPending}
                className="h-9"
              />
            )}
          </div>

          {resourceType === 'function' ? (
            <div className="space-y-2">
              <Label>{t('Trigger')}</Label>
              <div className="flex gap-2">
                <Button
                  type="button"
                  variant={trigger === 'cron' ? 'default' : 'outline'}
                  size="sm"
                  className="h-8 text-[12px]"
                  onClick={() => setTrigger('cron')}
                  disabled={createMutation.isPending}
                >
                  {t('Cron')}
                </Button>
                <Button
                  type="button"
                  variant={trigger === 'interval' ? 'default' : 'outline'}
                  size="sm"
                  className="h-8 text-[12px]"
                  onClick={() => setTrigger('interval')}
                  disabled={createMutation.isPending}
                >
                  {t('Interval')}
                </Button>
              </div>
            </div>
          ) : null}

          {trigger === 'cron' ? (
            <div className="space-y-2">
              <Label htmlFor="schedule-cron">{t('Cron expression')}</Label>
              <Input
                id="schedule-cron"
                value={cron}
                onChange={(event) => setCron(event.target.value)}
                placeholder="5 4 * * *"
                className="h-9 font-mono text-[12px]"
                disabled={createMutation.isPending}
              />
              <p className="text-[12px] text-muted-foreground">
                {t('Uses standard five-field cron syntax, for example')}{' '}
                <code>5 4 * * *</code>.
              </p>
            </div>
          ) : (
            <div className="space-y-2">
              <Label htmlFor="schedule-interval">
                {t('Interval (minutes)')}
              </Label>
              <Input
                id="schedule-interval"
                type="number"
                min={1}
                value={interval}
                onChange={(event) => setInterval(event.target.value)}
                className="h-9"
                disabled={createMutation.isPending}
              />
            </div>
          )}

          <div className="flex items-center justify-between gap-4 rounded-lg border border-border px-3 py-2.5">
            <div>
              <Label htmlFor="schedule-active" className="text-[13px]">
                {t('Active')}
              </Label>
              <p className="text-[12px] text-muted-foreground">
                {t('Inactive schedules are stored but do not run.')}
              </p>
            </div>
            <Switch
              id="schedule-active"
              checked={active}
              onCheckedChange={setActive}
              disabled={createMutation.isPending}
            />
          </div>

          <div className="space-y-2">
            <Label htmlFor="schedule-data">{t('Data (optional)')}</Label>
            <Textarea
              id="schedule-data"
              value={data}
              onChange={(event) => setData(event.target.value)}
              placeholder={'{"key": "value"}'}
              className="min-h-[72px] resize-none font-mono text-[12px]"
              disabled={createMutation.isPending}
            />
            <p className="text-[12px] text-muted-foreground">
              {t('JSON passed to the resource when the schedule runs.')}
            </p>
          </div>

          {formError ? (
            <p className="text-[12px] text-destructive">{formError}</p>
          ) : null}
        </div>
        <div className="flex flex-col-reverse gap-2 border-t border-border bg-muted/30 px-6 py-4 sm:flex-row sm:justify-end">
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-9 text-[13px]"
            onClick={() => handleOpenChange(false)}
            disabled={createMutation.isPending}
          >
            {t('Cancel')}
          </Button>
          <Button
            type="button"
            size="sm"
            className="h-9 text-[13px]"
            onClick={handleSubmit}
            disabled={createMutation.isPending}
          >
            {t('Create schedule')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

interface ScheduleDetailsProps {
  projectId: string
  scheduleId: string
  onOpenChange: (open: boolean) => void
}

function ScheduleDetails({
  projectId,
  scheduleId,
  onOpenChange,
}: ScheduleDetailsProps) {
  const t = useT()
  const { data: schedule, isLoading, error } = useSchedule(projectId, scheduleId)

  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg p-0">
        <DialogHeader className="px-6 pt-6 pb-4 text-start">
          <DialogTitle>{t('Schedule details')}</DialogTitle>
          <DialogDescription className="text-[13px] mt-2 font-mono">
            {scheduleId}
          </DialogDescription>
        </DialogHeader>
        <div className="border-t border-border" />
        <div className="px-6 py-4">
          {isLoading ? (
            <p className="text-[13px] text-muted-foreground">
              {t('Loading schedule...')}
            </p>
          ) : error || !schedule ? (
            <p className="text-[13px] text-muted-foreground">
              {getErrorMessage(error, t('Failed to load the schedule'))}
            </p>
          ) : (
            <ScheduleFields schedule={schedule} />
          )}
        </div>
        <div className="flex flex-col-reverse gap-2 border-t border-border bg-muted/30 px-6 py-4 sm:flex-row sm:justify-end">
          <TooltipProvider delayDuration={0}>
            <Tooltip>
              <TooltipTrigger asChild>
                <span className="inline-flex">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="h-9 text-[13px]"
                    disabled
                  >
                    <Pencil className="me-1.5 h-3.5 w-3.5" />
                    {t('Update')}
                  </Button>
                </span>
              </TooltipTrigger>
              <TooltipContent className="max-w-xs text-xs">
                {t(
                  'Not available: this Worker does not implement PATCH /v1/projects/:projectId/schedules/:scheduleId.',
                )}
              </TooltipContent>
            </Tooltip>
            <Tooltip>
              <TooltipTrigger asChild>
                <span className="inline-flex">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="h-9 text-[13px]"
                    disabled
                  >
                    <Trash2 className="me-1.5 h-3.5 w-3.5" />
                    {t('Delete')}
                  </Button>
                </span>
              </TooltipTrigger>
              <TooltipContent className="max-w-xs text-xs">
                {t(
                  'Not available: this Worker does not implement DELETE /v1/projects/:projectId/schedules/:scheduleId.',
                )}
              </TooltipContent>
            </Tooltip>
          </TooltipProvider>
          <Button
            type="button"
            size="sm"
            className="h-9 text-[13px]"
            onClick={() => onOpenChange(false)}
          >
            {t('Close')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  )
}

function ScheduleFields({ schedule }: { schedule: Models.Schedule }) {
  const t = useT()
  const fields: Array<{ label: string; value: React.ReactNode }> = [
    { label: t('Resource type'), value: schedule.resourceType },
    {
      label: t('Resource ID'),
      value: <span className="font-mono">{schedule.resourceId}</span>,
    },
    {
      label: t('Trigger'),
      value: schedule.interval
        ? `${schedule.interval} ${t('minutes')}`
        : schedule.schedule || '-',
    },
    {
      label: t('Status'),
      value: (
        <Badge
          variant={schedule.active ? 'success' : 'warning'}
          className="text-[10px]"
        >
          {schedule.active ? t('Active') : t('Paused')}
        </Badge>
      ),
    },
    {
      label: t('Region'),
      value: schedule.region || '-',
    },
    {
      label: t('Created'),
      value: <DateTooltip date={schedule.$createdAt} />,
    },
    {
      label: t('Data'),
      value: (
        <pre className="max-h-40 overflow-auto rounded-md bg-muted p-2 font-mono text-[11px]">
          {JSON.stringify(schedule.data ?? {}, null, 2)}
        </pre>
      ),
    },
  ]

  return (
    <dl className="grid gap-3 sm:grid-cols-2">
      {fields.map((field) => (
        <div key={field.label} className="space-y-1">
          <dt className="text-[12px] text-muted-foreground">{field.label}</dt>
          <dd className="text-[13px] text-foreground">{field.value}</dd>
        </div>
      ))}
    </dl>
  )
}