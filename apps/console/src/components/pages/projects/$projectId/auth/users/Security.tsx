import { useState, type FormEvent } from 'react'
import { useNavigate } from '@tanstack/react-router'
import {
  AlertTriangle,
  Check,
  Copy,
  Download,
  Fingerprint,
  KeyRound,
  Loader2,
  Pencil,
  RefreshCw,
  Trash2,
  X,
} from 'lucide-react'
import { toast } from 'sonner'
import type { Models } from '@appwrite.io/console'
import { ServiceHeader } from '../../shared/ServiceHeader'
import { DetailResourceHeaderTitle } from '@/components/global/shared/ResourceTitleSwitcher'
import { ConfirmActionDialog } from '@/components/global/shared/ConfirmActionDialog'
import { DateTooltip } from '@/components/global/shared/DateTooltip'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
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
  TooltipTrigger,
} from '@/components/ui/tooltip'
import { useUser } from '@/lib/react-query/hooks/users'
import {
  useCreateUserMFARecoveryCodes,
  useDeleteUserPasskey,
  useUpdateUserMFARecoveryCodes,
  useUpdateUserPasskey,
  useUserMFARecoveryCodes,
  useUserPasskeys,
} from '@/lib/react-query/hooks/user-security'
import { getErrorMessage } from '@/lib/utils/error-formatting'
import { useT } from '@/lib/i18n/translate'

const HEAD_CLASS =
  'px-4 py-3 text-[12px] font-semibold text-muted-foreground uppercase tracking-wider'

interface SecurityViewProps {
  projectId: string
  userId: string
}

/**
 * Admin view of a project user's security material: registered passkeys and
 * MFA recovery codes.
 *
 * Passkey registration stays a self-service flow in the app (`/account/passkeys`
 * for the console account, the SDK passkey ceremony for a project user).
 * Admins can inspect, rename and revoke existing passkeys, and generate or
 * rotate recovery codes.
 */
export function SecurityView({ projectId, userId }: SecurityViewProps) {
  const t = useT()
  const navigate = useNavigate()
  const {
    data: user,
    isLoading: userLoading,
    error: userError,
  } = useUser(projectId, userId)

  const handleBack = () => {
    navigate({
      to: '/projects/$projectId/auth/users/$userId',
      params: { projectId, userId },
    })
  }

  if (userLoading) {
    return (
      <div className="flex h-full items-center justify-center">
        <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
      </div>
    )
  }

  if (userError || !user) {
    return (
      <div className="flex h-full items-center justify-center">
        <div className="rounded-lg border border-border bg-card px-6 py-12 text-center">
          <p className="mb-2 text-[13px] text-destructive">
            {t('Error loading user')}
          </p>
          <p className="text-[12px] text-muted-foreground">
            {userError instanceof Error
              ? userError.message
              : t('User not found')}
          </p>
        </div>
      </div>
    )
  }

  const displayName = user.name || user.email || user.phone || t('Anonymous')

  return (
    <div className="flex flex-col">
      <ServiceHeader
        title={
          <DetailResourceHeaderTitle
            kind="user"
            label={displayName}
            resourceId={user.$id}
            projectId={projectId}
            back={{
              onClick: handleBack,
              'aria-label': t('Back to user'),
            }}
          />
        }
        titleRightContent={
          <Badge variant="info" className="text-[11px]">
            {t('Security')}
          </Badge>
        }
        showFilters={false}
        hideToolbar
        fullWidthBorder
      />
      <div className="mx-auto w-full max-w-7xl flex-1 px-4 py-4 sm:px-6 sm:py-6">
        <div className="space-y-4">
          <p className="text-[13px] text-muted-foreground">
            {t(
              'Manage the passkeys and MFA recovery codes issued for this user.',
            )}
          </p>
          <PasskeysCard projectId={projectId} userId={userId} />
          <RecoveryCodesCard
            projectId={projectId}
            userId={userId}
            mfaEnabled={!!user.mfa}
          />
        </div>
      </div>
    </div>
  )
}

function PasskeysCard({
  projectId,
  userId,
}: {
  projectId: string
  userId: string
}) {
  const t = useT()
  const { data, isLoading, isError, isRefetching, refetch } = useUserPasskeys(
    projectId,
    userId,
  )
  const updatePasskey = useUpdateUserPasskey(projectId, userId)
  const deletePasskey = useDeleteUserPasskey(projectId, userId)

  const passkeys = data?.passkeys ?? []
  const [editing, setEditing] = useState<{ id: string; name: string } | null>(
    null,
  )
  const [passkeyToDelete, setPasskeyToDelete] = useState<Models.Passkey | null>(
    null,
  )
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false)

  const handleRename = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!editing) return
    const name = editing.name.trim()
    const current = passkeys.find((passkey) => passkey.$id === editing.id)
    if (name === '' || name === current?.name) {
      setEditing(null)
      return
    }
    updatePasskey.mutate(
      { passkeyId: editing.id, name },
      {
        onSuccess: () => {
          setEditing(null)
          toast.success(t('Passkey renamed'))
        },
        onError: (error) => {
          toast.error(getErrorMessage(error, t('Failed to rename passkey')))
        },
      },
    )
  }

  const handleDelete = () => {
    if (!passkeyToDelete) return
    deletePasskey.mutate(passkeyToDelete.$id, {
      onSuccess: () => {
        setDeleteDialogOpen(false)
        toast.success(t('Passkey deleted'))
      },
      onError: (error) => {
        setDeleteDialogOpen(false)
        toast.error(getErrorMessage(error, t('Failed to delete passkey')))
      },
    })
  }

  return (
    <section className="overflow-hidden rounded-xl border border-border bg-card/50">
      <div className="px-6 py-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h3 className="text-[15px] font-semibold text-foreground">
              {t('Passkeys')}
            </h3>
            <p className="mt-2 max-w-2xl text-[13px] text-muted-foreground">
              {t(
                'Passkeys are created by the user from your app sign-in flow. Administrators can rename or revoke them here.',
              )}
            </p>
          </div>
          <Tooltip>
            <TooltipTrigger asChild>
              <div>
                <Button
                  variant="outline"
                  size="sm"
                  className="h-8 gap-1.5 text-[13px]"
                  disabled
                >
                  <Fingerprint className="h-4 w-4" />
                  {t('Add passkey')}
                </Button>
              </div>
            </TooltipTrigger>
            <TooltipContent>
              {t(
                'Passkeys are registered by the user on their device, not by an administrator.',
              )}
            </TooltipContent>
          </Tooltip>
        </div>
      </div>
      <div className="border-t border-border" />
      {isLoading && passkeys.length === 0 ? (
        <div className="flex items-center justify-center px-6 py-8">
          <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
        </div>
      ) : isError && passkeys.length === 0 ? (
        <div className="px-6 py-4">
          <div className="rounded-lg border border-border bg-muted/30 p-6 text-center">
            <p className="mb-3 text-[14px] font-medium text-foreground">
              {t('Failed to load passkeys')}
            </p>
            <Button
              variant="outline"
              size="sm"
              className="h-8 text-[13px]"
              onClick={() => void refetch()}
              disabled={isRefetching}
            >
              {t('Try again')}
            </Button>
          </div>
        </div>
      ) : passkeys.length === 0 ? (
        <div className="px-6 py-4">
          <div className="rounded-lg border border-border bg-muted/30 p-6 text-center">
            <Fingerprint className="mx-auto mb-2 h-6 w-6 text-muted-foreground" />
            <p className="mb-1 text-[14px] font-medium text-foreground">
              {t('No passkeys yet')}
            </p>
            <p className="text-[13px] text-muted-foreground">
              {t(
                'This user has not registered a passkey. They can add one from your app sign-in flow.',
              )}
            </p>
          </div>
        </div>
      ) : (
        <Table>
          <TableHeader>
            <TableRow className="border-b border-border hover:bg-transparent">
              <TableHead className={`${HEAD_CLASS} ps-6`}>
                {t('Name')}
              </TableHead>
              <TableHead className={HEAD_CLASS}>{t('Added')}</TableHead>
              <TableHead className={HEAD_CLASS}>{t('Last used')}</TableHead>
              <TableHead className={`${HEAD_CLASS} w-[96px] pe-6`} />
            </TableRow>
          </TableHeader>
          <TableBody>
            {passkeys.map((passkey) => {
              const isEditing = editing?.id === passkey.$id
              return (
                <TableRow key={passkey.$id} data-passkey-id={passkey.$id}>
                  <TableCell className="py-3 pe-4 ps-6">
                    {isEditing ? (
                      <form
                        onSubmit={handleRename}
                        className="flex items-center gap-1"
                      >
                        <Input
                          autoFocus
                          value={editing.name}
                          maxLength={128}
                          aria-label={t('Passkey name')}
                          className="h-8 text-[13px]"
                          disabled={updatePasskey.isPending}
                          onChange={(event) =>
                            setEditing({
                              id: passkey.$id,
                              name: event.target.value,
                            })
                          }
                          onKeyDown={(event) => {
                            if (event.key === 'Escape') setEditing(null)
                          }}
                        />
                        <Button
                          type="submit"
                          variant="ghost"
                          size="sm"
                          className="h-7 w-7 p-0"
                          disabled={updatePasskey.isPending}
                          aria-label={t('Save name')}
                        >
                          <Check className="h-4 w-4" />
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          className="h-7 w-7 p-0"
                          disabled={updatePasskey.isPending}
                          onClick={() => setEditing(null)}
                          aria-label={t('Cancel')}
                        >
                          <X className="h-4 w-4" />
                        </Button>
                      </form>
                    ) : (
                      <span className="flex items-center gap-2 text-[13px] font-medium text-foreground">
                        <Fingerprint className="h-4 w-4 shrink-0 text-muted-foreground" />
                        <span className="truncate">
                          {passkey.name || t('Passkey')}
                        </span>
                      </span>
                    )}
                  </TableCell>
                  <TableCell className="px-4 py-3">
                    <DateTooltip
                      date={new Date(passkey.$createdAt)}
                      className="text-[12px] text-muted-foreground"
                    />
                  </TableCell>
                  <TableCell className="px-4 py-3">
                    {passkey.accessedAt ? (
                      <DateTooltip
                        date={new Date(passkey.accessedAt)}
                        className="text-[12px] text-muted-foreground"
                      />
                    ) : (
                      <span className="text-[12px] text-muted-foreground">
                        {t('Never')}
                      </span>
                    )}
                  </TableCell>
                  <TableCell className="py-3 pe-6 ps-4">
                    <div className="flex justify-end gap-1">
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-7 w-7 p-0"
                        onClick={() =>
                          setEditing({ id: passkey.$id, name: passkey.name })
                        }
                        disabled={isEditing}
                        aria-label={t('Rename passkey')}
                      >
                        <Pencil className="h-4 w-4" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-7 w-7 p-0"
                        onClick={() => {
                          setPasskeyToDelete(passkey)
                          setDeleteDialogOpen(true)
                        }}
                        disabled={deletePasskey.isPending}
                        aria-label={t('Delete passkey')}
                      >
                        <Trash2 className="h-4 w-4" />
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      )}
      <ConfirmActionDialog
        open={deleteDialogOpen}
        onOpenChange={setDeleteDialogOpen}
        title="Delete passkey"
        description={
          <>
            {t(
              'The user will no longer be able to sign in with this passkey. This action cannot be undone.',
            )}
            {passkeyToDelete ? (
              <span className="mt-3 flex items-center gap-2 font-medium text-foreground">
                <Fingerprint className="h-4 w-4 shrink-0 text-muted-foreground" />
                <span className="truncate">
                  {passkeyToDelete.name || t('Passkey')}
                </span>
              </span>
            ) : null}
          </>
        }
        confirmLabel="Delete"
        confirmVariant="destructive"
        onConfirm={handleDelete}
        isConfirming={deletePasskey.isPending}
      />
    </section>
  )
}

function RecoveryCodesCard({
  projectId,
  userId,
  mfaEnabled,
}: {
  projectId: string
  userId: string
  mfaEnabled: boolean
}) {
  const t = useT()
  const {
    data: storedCodes,
    isLoading,
    isError,
    isRefetching,
    refetch,
  } = useUserMFARecoveryCodes(projectId, userId)
  const createCodes = useCreateUserMFARecoveryCodes(projectId, userId)
  const updateCodes = useUpdateUserMFARecoveryCodes(projectId, userId)

  const [displayedCodes, setDisplayedCodes] = useState<string[]>([])
  const [codesDialogOpen, setCodesDialogOpen] = useState(false)
  const [regenerateDialogOpen, setRegenerateDialogOpen] = useState(false)

  const hasCodes = (storedCodes?.length ?? 0) > 0
  const generationDisabledReason = !mfaEnabled
    ? t('Enable MFA for this user before generating recovery codes.')
    : null

  const showCodes = (codes: string[]) => {
    setDisplayedCodes(codes)
    setCodesDialogOpen(true)
  }

  const handleCreate = () => {
    createCodes.mutate(undefined, {
      onSuccess: (data) => {
        showCodes(data.recoveryCodes ?? [])
        toast.success(t('Recovery codes generated'))
      },
      onError: (error) => {
        toast.error(
          getErrorMessage(error, t('Failed to generate recovery codes')),
        )
      },
    })
  }

  const handleRegenerate = () => {
    updateCodes.mutate(undefined, {
      onSuccess: (data) => {
        setRegenerateDialogOpen(false)
        showCodes(data.recoveryCodes ?? [])
        toast.success(t('Recovery codes regenerated'))
      },
      onError: (error) => {
        setRegenerateDialogOpen(false)
        toast.error(
          getErrorMessage(error, t('Failed to regenerate recovery codes')),
        )
      },
    })
  }

  const handleView = () => {
    if (storedCodes) showCodes(storedCodes)
  }

  return (
    <section className="overflow-hidden rounded-xl border border-border bg-card/50">
      <div className="flex flex-wrap items-start justify-between gap-3 px-6 py-4">
        <div>
          <h3 className="text-[15px] font-semibold text-foreground">
            {t('MFA recovery codes')}
          </h3>
          <p className="mt-2 max-w-2xl text-[13px] text-muted-foreground">
            {t(
              'Recovery codes let this user sign in when their second factor is unavailable. Each code works once.',
            )}
          </p>
        </div>
        <div className="flex flex-wrap gap-2">
          {hasCodes ? (
            <>
              <Button
                variant="outline"
                size="sm"
                className="h-8 gap-1.5 text-[13px]"
                onClick={handleView}
                disabled={isLoading || isError}
              >
                <KeyRound className="h-4 w-4" />
                {t('View codes')}
              </Button>
              <Tooltip>
                <TooltipTrigger asChild>
                  <div>
                    <Button
                      variant="outline"
                      size="sm"
                      className="h-8 gap-1.5 text-[13px]"
                      onClick={() => setRegenerateDialogOpen(true)}
                      disabled={
                        !!generationDisabledReason || updateCodes.isPending
                      }
                    >
                      <RefreshCw className="h-4 w-4" />
                      {t('Regenerate')}
                    </Button>
                  </div>
                </TooltipTrigger>
                {generationDisabledReason ? (
                  <TooltipContent>{generationDisabledReason}</TooltipContent>
                ) : null}
              </Tooltip>
            </>
          ) : (
            <Tooltip>
              <TooltipTrigger asChild>
                <div>
                  <Button
                    variant="outline"
                    size="sm"
                    className="h-8 gap-1.5 text-[13px]"
                    onClick={handleCreate}
                    disabled={
                      !!generationDisabledReason || createCodes.isPending
                    }
                  >
                    <KeyRound className="h-4 w-4" />
                    {t('Generate recovery codes')}
                  </Button>
                </div>
              </TooltipTrigger>
              {generationDisabledReason ? (
                <TooltipContent>{generationDisabledReason}</TooltipContent>
              ) : null}
            </Tooltip>
          )}
        </div>
      </div>
      <div className="border-t border-border" />
      <div className="px-6 py-4">
        {isLoading ? (
          <div className="flex items-center gap-2 text-[13px] text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" />
            {t('Loading recovery codes...')}
          </div>
        ) : isError ? (
          <div className="rounded-lg border border-border bg-muted/30 p-6 text-center">
            <p className="mb-3 text-[14px] font-medium text-foreground">
              {t('Failed to load recovery codes')}
            </p>
            <Button
              variant="outline"
              size="sm"
              className="h-8 text-[13px]"
              onClick={() => void refetch()}
              disabled={isRefetching}
            >
              {t('Try again')}
            </Button>
          </div>
        ) : hasCodes ? (
          <div className="flex flex-wrap items-center gap-2 text-[13px] text-muted-foreground">
            <Badge variant="success" className="text-[10px]">
              {t('Generated')}
            </Badge>
            <span>
              {t(
                'Recovery codes are ready. Regenerating invalidates every existing code.',
              )}
            </span>
          </div>
        ) : !mfaEnabled ? (
          <Alert
            variant="default"
            className="border-orange-500/30 bg-orange-500/5"
          >
            <AlertTriangle className="h-4 w-4 text-orange-600 dark:text-orange-400" />
            <AlertTitle className="text-[13px] text-orange-700 dark:text-orange-300">
              {t('MFA is disabled for this user')}
            </AlertTitle>
            <AlertDescription className="text-[12px] text-muted-foreground">
              {t(
                'Enable MFA from the user overview before generating recovery codes.',
              )}
            </AlertDescription>
          </Alert>
        ) : (
          <p className="text-[13px] text-muted-foreground">
            {t('No recovery codes have been generated for this user yet.')}
          </p>
        )}
      </div>

      <ConfirmActionDialog
        open={regenerateDialogOpen}
        onOpenChange={setRegenerateDialogOpen}
        title="Regenerate recovery codes"
        description={t(
          'Every recovery code issued for this user stops working immediately. Share the new codes with the user after they are generated.',
        )}
        confirmLabel="Regenerate"
        onConfirm={handleRegenerate}
        isConfirming={updateCodes.isPending}
      />

      <RecoveryCodesDialog
        open={codesDialogOpen}
        onOpenChange={setCodesDialogOpen}
        codes={displayedCodes}
        userId={userId}
      />
    </section>
  )
}

function RecoveryCodesDialog({
  open,
  onOpenChange,
  codes,
  userId,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  codes: string[]
  userId: string
}) {
  const t = useT()
  const text = codes.join('\n')

  const copy = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('Copied to clipboard'))
    } catch {
      toast.error(t('Could not copy to clipboard'))
    }
  }

  const download = () => {
    const blob = new Blob([text], { type: 'text/plain' })
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = `recovery-codes-${userId}.txt`
    document.body.appendChild(link)
    link.click()
    link.remove()
    URL.revokeObjectURL(url)
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg p-0">
        <DialogHeader className="px-6 pt-6 pb-4 text-start">
          <DialogTitle>{t('Recovery codes')}</DialogTitle>
          <DialogDescription className="mt-2 text-[13px]">
            {t(
              'Share these codes with the user through a secure channel. Each code can only be used once.',
            )}
          </DialogDescription>
        </DialogHeader>
        <div className="border-t border-border" />
        <div className="space-y-4 px-6 py-4">
          <div className="flex gap-3 rounded-lg border border-orange-500/30 bg-orange-500/10 p-3">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-orange-600 dark:text-orange-400" />
            <div className="space-y-1">
              <p className="text-[13px] font-medium text-orange-700 dark:text-orange-300">
                {t('Save these recovery codes now.')}
              </p>
              <p className="text-[13px] text-muted-foreground">
                {t(
                  'Anyone with a code can pass this user second factor check.',
                )}
              </p>
            </div>
          </div>
          <div className="flex flex-col gap-2 sm:flex-row sm:justify-end">
            <Button
              variant="ghost"
              size="sm"
              className="h-9 justify-start text-[13px]"
              onClick={() => void copy(text)}
              disabled={codes.length === 0}
            >
              <Copy className="me-1.5 h-4 w-4" />
              {t('Copy all')}
            </Button>
            <Button
              variant="outline"
              size="sm"
              className="h-9 justify-start text-[13px]"
              onClick={download}
              disabled={codes.length === 0}
            >
              <Download className="me-1.5 h-4 w-4" />
              {t('Download .txt')}
            </Button>
          </div>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {codes.map((code, index) => (
              <div
                key={`${code}-${index}`}
                className="flex items-center justify-between rounded-md border border-border bg-muted/30 px-3 py-2"
              >
                <code className="font-mono text-[13px]">{code}</code>
                <Button
                  variant="ghost"
                  size="sm"
                  className="h-7 w-7 p-0"
                  onClick={() => void copy(code)}
                  aria-label={t('Copy code')}
                >
                  <Copy className="h-4 w-4" />
                </Button>
              </div>
            ))}
          </div>
        </div>
        <div className="flex flex-col-reverse gap-2 border-t border-border bg-muted/30 px-6 py-4 sm:flex-row sm:justify-end">
          <Button
            variant="outline"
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
