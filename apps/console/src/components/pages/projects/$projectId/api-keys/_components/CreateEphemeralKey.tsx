import { useEffect, useState } from 'react'
import { AlertCircle, CheckCircle2, Copy, KeyRound } from 'lucide-react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Textarea } from '@/components/ui/textarea'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { ScopeEditor } from '@/components/global/shared/ScopeEditor'
import { DateTooltip } from '@/components/global/shared/DateTooltip'
import {
  useCreateEphemeralKey,
  useCreateOrganizationEphemeralKey,
} from '@/lib/react-query/hooks'
import { copyToClipboard } from '@/lib/utils/context-menu'
import { getErrorMessage } from '@/lib/utils/error-formatting'
import { useT } from '@/lib/i18n/translate'
import type { EphemeralKeyResult } from '@/lib/react-query/hooks'

const DURATIONS = [
  { value: 300, label: '5 minutes' },
  { value: 900, label: '15 minutes' },
  { value: 1_800, label: '30 minutes' },
  { value: 3_600, label: '1 hour' },
] as const

type Phase = 'form' | 'creating' | 'success' | 'error'

interface CreateEphemeralKeyProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  projectId: string
  /**
   * When set, the key is created through the organization route
   * `POST /v1/organization/projects/:projectId/keys/ephemeral`.
   */
  organizationId?: string
}

export function CreateEphemeralKey({
  open,
  onOpenChange,
  projectId,
  organizationId,
}: CreateEphemeralKeyProps) {
  const t = useT()
  const projectMutation = useCreateEphemeralKey(projectId)
  const organizationMutation = useCreateOrganizationEphemeralKey(organizationId)
  const [scopes, setScopes] = useState<string[]>([])
  const [duration, setDuration] = useState<number>(3_600)
  const [phase, setPhase] = useState<Phase>('form')
  const [result, setResult] = useState<EphemeralKeyResult | null>(null)
  const [errorMessage, setErrorMessage] = useState('')

  const mutation = organizationId ? organizationMutation : projectMutation
  const isBusy = phase === 'creating' || mutation.isPending

  useEffect(() => {
    if (!open) return
    setScopes([])
    setDuration(3_600)
    setPhase('form')
    setResult(null)
    setErrorMessage('')
  }, [open])

  const handleOpenChange = (next: boolean) => {
    if (isBusy) return
    onOpenChange(next)
  }

  const handleCreate = async () => {
    setPhase('creating')
    setErrorMessage('')
    try {
      const key = organizationId
        ? await organizationMutation.mutateAsync({
            projectId,
            scopes,
            duration,
          })
        : await projectMutation.mutateAsync({ scopes, duration })
      setResult(key)
      setPhase('success')
    } catch (error) {
      setErrorMessage(
        getErrorMessage(error, t('Failed to create ephemeral API key')),
      )
      setPhase('error')
    }
  }

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent className="sm:max-w-lg p-0">
        <DialogHeader className="px-6 pt-6 pb-4 text-start">
          <DialogTitle>{t('Create ephemeral API key')}</DialogTitle>
          <DialogDescription className="text-[13px] mt-2">
            {t(
              'A short-lived key for scripts and API Explorer requests. The key expires automatically and is never listed with the other API keys.',
            )}
          </DialogDescription>
        </DialogHeader>
        <div className="border-t border-border" />

        <div className="px-6 pb-4 pt-0">
          {phase === 'form' || phase === 'creating' ? (
            <div className="space-y-4">
              <div className="space-y-2">
                <Label>{t('Scopes')}</Label>
                <ScopeEditor
                  value={scopes}
                  onChange={setScopes}
                  disabled={isBusy}
                  catalog="project"
                />
                <p className="text-[12px] text-muted-foreground">
                  {t(
                    'The key can do only what the selected scopes allow. Select at least one scope.',
                  )}
                </p>
              </div>
              <div className="space-y-2">
                <Label htmlFor="ephemeral-duration">
                  {t('Expires in')}
                </Label>
                <Select
                  value={String(duration)}
                  onValueChange={(value) => setDuration(Number(value))}
                  disabled={isBusy}
                >
                  <SelectTrigger id="ephemeral-duration" className="h-9">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {DURATIONS.map((option) => (
                      <SelectItem key={option.value} value={String(option.value)}>
                        {t(option.label)}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <p className="text-[12px] text-muted-foreground">
                  {t('Maximum duration is 1 hour. The timer starts now.')}
                </p>
              </div>
              {phase === 'error' ? (
                <Alert variant="destructive" className="border-destructive/30">
                  <AlertCircle className="h-4 w-4" />
                  <AlertDescription className="text-[13px]">
                    {errorMessage}
                  </AlertDescription>
                </Alert>
              ) : null}
            </div>
          ) : null}

          {phase === 'success' && result ? (
            <div className="space-y-4">
              <div className="flex items-start gap-3 rounded-lg border border-green-600/30 bg-green-600/5 px-3 py-3">
                <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0 text-green-600" />
                <div className="min-w-0 space-y-1">
                  <p className="text-[13px] font-medium text-foreground">
                    {t('Ephemeral API key created')}
                  </p>
                  <p className="text-[12px] text-muted-foreground">
                    {t('Expires')}{' '}
                    <DateTooltip date={result.expire} />.{' '}
                    {t(
                      'Copy it now: it is not stored in the key list and cannot be shown again.',
                    )}
                  </p>
                </div>
              </div>
              <div className="space-y-2">
                <Label htmlFor="ephemeral-secret">{t('API key')}</Label>
                <Textarea
                  id="ephemeral-secret"
                  readOnly
                  value={result.secret}
                  className="min-h-[96px] resize-none break-all font-mono text-[12px]"
                  onClick={(event) => event.currentTarget.select()}
                />
                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="h-8 text-[12px]"
                    onClick={() =>
                      copyToClipboard(t('API key'), result.secret)
                    }
                  >
                    <Copy className="me-1.5 h-3.5 w-3.5" />
                    {t('Copy key')}
                  </Button>
                  <span className="flex items-center gap-1.5 text-[12px] text-muted-foreground">
                    <KeyRound className="h-3.5 w-3.5" />
                    {result.scopes.length} {t('scopes')}
                  </span>
                </div>
              </div>
            </div>
          ) : null}
        </div>

        <div className="flex flex-col-reverse gap-2 border-t border-border bg-muted/30 px-6 py-4 sm:flex-row sm:justify-end">
          {phase === 'form' || phase === 'error' ? (
            <>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-9 text-[13px]"
                onClick={() => handleOpenChange(false)}
                disabled={isBusy}
              >
                {t('Cancel')}
              </Button>
              <Button
                type="button"
                size="sm"
                className="h-9 text-[13px]"
                onClick={handleCreate}
                disabled={isBusy || scopes.length === 0}
              >
                {t('Create key')}
              </Button>
            </>
          ) : null}
          {phase === 'creating' ? (
            <Button type="button" size="sm" className="h-9 text-[13px]" disabled>
              {t('Create key')}
            </Button>
          ) : null}
          {phase === 'success' ? (
            <Button
              type="button"
              size="sm"
              className="h-9 text-[13px]"
              onClick={() => handleOpenChange(false)}
            >
              {t('Done')}
            </Button>
          ) : null}
        </div>
      </DialogContent>
    </Dialog>
  )
}