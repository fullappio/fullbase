import {
  useEffect,
  useId,
  useRef,
  type ComponentType,
  type ReactNode,
} from 'react'
import { cn } from '@/lib/utils'
import { useFocusTrap } from '@/hooks/use-keyboard-shortcuts'

type FullScreenCurtainProps = {
  icon: ComponentType<{ className?: string; 'aria-hidden'?: boolean }>
  /** `destructive` tints the icon badge red for blocks and security warnings. */
  tone?: 'muted' | 'destructive'
  title: ReactNode
  description?: ReactNode
  /** Primary and secondary actions, laid out in a responsive row. */
  actions?: ReactNode
  /** Extra content rendered below the actions (e.g. a ghost "Back" button). */
  footer?: ReactNode
  /** Content between the description and the actions. */
  children?: ReactNode
  /** Stacking order; defaults to `z-[120]`. */
  className?: string
  /**
   * `dialog` (default) makes the curtain a labelled modal that traps focus.
   * Use `alert` only for assertive announcements that need no interaction.
   */
  role?: 'alert' | 'dialog'
}

const FOCUSABLE =
  'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'

/**
 * Full-viewport blocking curtain with a centered icon, title, description,
 * and actions. Shared by project blocks, offline state, and account warnings.
 */
export function FullScreenCurtain({
  icon: Icon,
  tone = 'muted',
  title,
  description,
  actions,
  footer,
  children,
  className,
  role = 'dialog',
}: FullScreenCurtainProps) {
  const titleId = useId()
  const containerRef = useRef<HTMLDivElement>(null)
  const isDialog = role === 'dialog'

  // A modal curtain must trap focus and restore it when it unmounts. The
  // curtain has no dismiss action (the user has to resolve the block), so
  // Escape deliberately does nothing.
  useFocusTrap(containerRef, isDialog)

  useEffect(() => {
    if (!isDialog) return
    const previous = document.activeElement as HTMLElement | null
    const container = containerRef.current
    const first = container?.querySelector<HTMLElement>(FOCUSABLE)
    ;(first ?? container)?.focus()
    return () => {
      if (previous?.isConnected) previous.focus()
    }
  }, [isDialog])

  return (
    <div
      ref={containerRef}
      role={role}
      aria-modal={isDialog ? true : undefined}
      aria-labelledby={isDialog ? titleId : undefined}
      aria-live={role === 'alert' ? 'assertive' : undefined}
      tabIndex={isDialog ? -1 : undefined}
      // A modal dialog open underneath turns off pointer events on the body,
      // which would leave the curtain's buttons unclickable
      className={cn(
        'pointer-events-auto fixed inset-0 z-[120] flex h-[100dvh] max-h-[100dvh] w-full items-center justify-center overflow-y-auto bg-background/95 backdrop-blur-sm outline-none',
        className,
      )}
    >
      <div className="mx-4 flex max-w-md flex-col items-center py-6 text-center">
        <div
          className={cn(
            'mb-6 flex size-16 items-center justify-center rounded-full',
            tone === 'destructive'
              ? 'bg-destructive/10 text-destructive'
              : 'bg-muted text-muted-foreground',
          )}
        >
          <Icon className="size-9" aria-hidden />
        </div>
        <h1 id={titleId} className="text-[22px] font-semibold text-foreground">
          {title}
        </h1>
        {description ? (
          <div className="mt-3 text-[15px] text-muted-foreground">
            {description}
          </div>
        ) : null}
        {children}
        {actions ? (
          <div className="mt-8 flex flex-col gap-3 sm:flex-row sm:gap-2">
            {actions}
          </div>
        ) : null}
        {footer}
      </div>
    </div>
  )
}
