# Console accessibility and route-guard fixes

Static source changes in `apps/console/src` that address the highest-impact
findings in [`console-ui-quality.md`](console-ui-quality.md) and
[`console-ui-coverage.md`](console-ui-coverage.md). This file is the only
artifact outside the Console sources.

- **Snapshot:** 2026-11-24, working tree at `6b13f2fa13` plus unrelated changes
  from other processes. Those unrelated changes (i18n dictionaries under
  `apps/console/src/lib/i18n/`, `crates/`, `packages/`) are not part of this
  work and were left untouched.
- **Not built or run:** Bun is not installed, `apps/console/node_modules` is
  absent, and no global `tsc`, `eslint` or `prettier` exists. The Console was
  not installed, built, served or opened in a browser, and no axe, Playwright or
  DevTools check was performed. Everything below is a source change plus
  token-level contrast arithmetic.
- **Contrast method:** OKLCH values were converted to linear sRGB and ratios
  computed with the WCAG relative-luminance formula, the same method as the
  audit. Ratios are token-level, not browser measurements. Alpha composites
  are computed in sRGB.
- **Scope:** no Rust Worker, API, configuration, RFC or other document was
  edited. Every change is inside `apps/console/src` except this file.

## 1. Contrast

### 1.1 Destructive text (A11Y-13)

`apps/console/src/styles.css:256`: the dark theme `--destructive` moves from
`oklch(0.396 0.141 25.723)` (`#8d3a3a`-ish, 1.74:1 on `#19191c`) to
`oklch(0.69 0.19 25.5)` (`#fb615b`).

| Surface | Before | After |
|---|---:|---:|
| `--background` `#19191c` | 1.74:1 | **5.80:1** |
| `--card` `#1d1d21` | 1.67:1 | **5.56:1** |
| `--muted` `#2d2d31` | 1.36:1 | **4.54:1** |
| 10% tint over background | n/a | **5.14:1** |

`--destructive` is used as a text colour in 347 source sites, so changing the
token fixes all of them without touching each call site. Filled destructive
surfaces keep white text: the `Button`/`Badge` destructive variants already use
`dark:bg-destructive/60`, whose composite (`#9c403e`) gives white text
**6.53:1**. No other solid `bg-destructive` site carries text.

### 1.2 Brand CTA (A11Y-14)

`apps/console/src/styles.css:695-697`: `--brand-cta` moves from `#fd366e`
(3.54:1 with white) to `#e11d55`.

| Pair | Before | After |
|---|---:|---:|
| white on CTA | 3.54:1 | **4.66:1** |
| white on CTA hover `#cf1b4f` | 3.09:1 (`opacity-90`) | **5.35:1** |

The hover is now a darker token instead of `opacity-90`
(`apps/console/src/components/ui/button.tsx:15`); lowering opacity also lowered
the text contrast, so the old hover failed independently. Debug themes map the
CTA to `--primary`; `apps/console/src/styles.css:712` derives their hover from
the same primary. `html.legacy` uses the same base at
`apps/console/src/styles.css:907`.

### 1.3 Focus ring (A11Y-15)

| Token | File:line | Before | After |
|---|---|---:|---:|
| light `--ring` | `styles.css:146` | 1.36:1 | **3.98:1** on white, 3.65:1 on `--muted` |
| dark `--ring` | `styles.css:262` | 2.33:1 | **4.08:1** on background, 3.19:1 on `--muted` |
| light `--sidebar-ring` | `styles.css:161` | 1.36:1 | 3.98:1 |
| dark `--sidebar-ring` | `styles.css:276` | 2.33:1 | 4.08:1 |
| global outline | `styles.css:721` | `outline-ring/50` | `outline-ring` (full opacity) |

`ring-ring/50` was also halving the ring at every component. It is replaced
with full-opacity `ring-ring` in the shared primitives and the page controls
that opted into the same class:

`accordion.tsx:48`, `badge.tsx:8`, `button.tsx:8`, `calendar.tsx:77`,
`calendar.tsx:208`, `checkbox.tsx:17`, `input.tsx:12`, `input-otp.tsx:52`,
`input-tags.tsx:188`, `navigation-menu.tsx:62`, `navigation-menu.tsx:132`,
`radio-group.tsx:30`, `scroll-area.tsx:24`, `select.tsx:38`, `slider.tsx:56`,
`switch.tsx:16`, `tabs.tsx:45`, `textarea.tsx:10`, `toggle.tsx:8`,
`global/cli-shell/CliSessionSidebar.tsx:201`,
`global/shared/DateRangePicker.tsx:610`,
`global/shared/TimeInput.tsx:351`,
`global/shared/settings-search/SettingsLayoutShell.tsx:117` and `:202`,
`pages/generator/_components/CoverEditorForm.tsx:215`,
`pages/home/TestimonialsSection.tsx:351`,
`pages/organizations/$orgId/marketplace/_components/MarketplaceSidebar.tsx:52`,
`pages/projects/$projectId/analytics/_components/BreakdownTabBar.tsx:24`,
`pages/projects/$projectId/auth/users/View.tsx:1398`,
`pages/projects/$projectId/databases/_components/ColumnDefaultValueField.tsx:55`,
`pages/projects/$projectId/databases/_components/DatabasesEmptyState.tsx:285`,
`pages/projects/$projectId/databases/mysql/_components/SqlEditorTabBar.tsx:191`,
`pages/projects/$projectId/databases/postgres/_components/SqlEditorTabBar.tsx:191`,
`pages/projects/$projectId/functions/CreateExecutionDrawer.tsx:42`,
`pages/projects/$projectId/functions/create/ManualCreateView.tsx:453`,
`pages/projects/$projectId/overview/_components/OverviewListCard.tsx:202` and
`:321`, `pages/projects/$projectId/overview/_components/ResourceQuickStart.tsx:166`
and `:219`, `pages/projects/$projectId/playground/_components/MessagesFilterBar.tsx:133`,
`pages/projects/$projectId/shared/CreateManualDeploymentModal.tsx:254`,
`pages/projects/$projectId/sites/create/ManualUploadView.tsx:401`,
`pages/projects/$projectId/storage/BucketSettings.tsx:1074`,
`pages/projects/$projectId/storage/_components/BucketSettings.tsx:1190`,
`pages/projects/$projectId/videos/_components/subtitle-editor/TimestampInput.tsx:304`.

The `ring-ring/40` variant on clickable cards is folded into the same change:
`SettingsLayoutShell.tsx:202`, `DatabasesEmptyState.tsx:285`,
`OverviewListCard.tsx:202` and `:321`, `ResourceQuickStart.tsx:166` and `:219`.

### 1.4 Input borders (A11Y-15, second half)

| Token | File:line | Before | After |
|---|---|---:|---:|
| light `--input` | `styles.css:144` | 1.23:1 | **3.37:1** on white, 3.09:1 on `--muted` |
| dark `--input` | `styles.css:260` | 1.28:1 | **3.93:1** on background, 3.07:1 on `--muted` |

`Input`, `Textarea`, `Select`, `Checkbox`, `RadioGroup`, `InputOtp` and
`InputTags` all use `border-input`/`dark:bg-input/*`, so the change applies
without touching those components.

### 1.5 Status badges (A11Y-16)

`apps/console/src/components/ui/badge.tsx:22-47`: light-mode status text moves
from the 600 to the 700 level; dark-mode 400-level text is unchanged.

| Variant | Before (on 10% tint over white) | After |
|---|---:|---:|
| `success`, `active`, `completed`, `verified` | 3.43:1 | **5.04:1** (`emerald-700`) |
| `warning`, `pending` | 2.95:1 | **4.62:1** (`amber-700`) |
| `error`, `failed`, `unverified` | 4.24:1 | **5.92:1** (`red-700`) |
| `info`, `deploymentBuilding` | 6.70:1 | unchanged |
| `processing`, `deploymentReady` | 4.75:1 | unchanged |

## 2. Accessible names

| File:line | Change |
|---|---|
| `components/global/shared/CopyableId.tsx:69-76,101-102,116` | Button gets `aria-label` (`Copy ID`, or `Copy <label>` when `copyLabel` is set) and `aria-describedby` pointing at the value span, so the ID is still exposed to assistive tech. The ID text is no longer the whole accessible name. |
| `CopyableId.tsx:134,144,147-149` | Icons are `aria-hidden`; a visually hidden `aria-live="polite"` region announces the copied state using the existing `Copied` key. |
| `pages/projects/$projectId/shared/ServiceHeader.tsx:576` | Search input gets `aria-label` from its placeholder (it had only a placeholder). |
| `ServiceHeader.tsx:640,661` | Import and export icon buttons get `aria-label` from their tooltip text. Tooltips alone are not names. |
| `ServiceHeader.tsx:703-706` | Header collapse toggle gets `aria-label` plus `aria-expanded`. |
| `pages/projects/$projectId/functions/ExecutionDetailsDrawer.tsx:552,562,574,598` | Previous, next, copy-link and delete icon buttons get `aria-label` and `aria-hidden` icons. |
| `pages/projects/$projectId/realtime/charts/ChannelsChart.tsx:195` | Info icon button gets `aria-label={t('More information')}` and an explicit `type="button"`. |
| `pages/projects/$projectId/storage/BucketDetail.tsx:296,309` | List/grid view toggles get `aria-label` and `aria-pressed`. |
| `BucketDetail.tsx:327` | Back arrow gets `aria-label={t('Back')}`. |

`RowActionsMenuTrigger` already renders a visually hidden `Actions` label, so
the shared row menu trigger needed no change.

New copy uses existing dictionary keys in both languages (`Copy ID`, `Copy`,
`Copied`, `Previous`, `Next`, `Copy link`, `Link copied!`, `Delete`,
`More information`, `List view`, `Grid view`, `Back`, `Import`, `Export`,
`Expand header`, `Collapse header`). `Sections` is a plain English fallback
used only when the header title is not a string; it is deliberately not
wrapped to avoid adding a missing translation key (see the open items).

## 3. Dialogs, curtains, focus trap and focus return

| File:line | Change |
|---|---|
| `components/global/shared/FullScreenCurtain.tsx:32-96` | `role` now defaults to `dialog`; the container gets `aria-modal`, `aria-labelledby` pointing at the `<h1>` (which now has a generated id), `tabIndex={-1}`, an initial focus target, a Tab trap via `useFocusTrap`, and focus restoration on unmount. `role="alert"` is still honoured for assertive announcements. Escape deliberately does nothing: every curtain is a blocking state with no dismiss action. This covers all nine `FullScreenCurtain` sites, including `BlockedProjectCurtain`, `PausedProjectCurtain`, `BudgetLimitProjectCurtain`, `PlanUsageLimitProjectCurtain`, `ZeroExpiredCurtain` (three branches) and `PasswordBreachCurtain`. |
| `components/global/csv-migrations/CsvImportBox.tsx:178-181,192-253` | The inline error dialog became a small `ImportErrorDialog` component: `role="dialog"`, `aria-modal`, `aria-labelledby` on the title, `useFocusTrap`, initial focus on Close, Escape and backdrop close, focus return to the element that opened it. The old handler only saw Escape if focus was already inside. |
| `components/global/layout/Sidebar.tsx:4,341,469-488,584,751` | Mobile navigation: `useFocusTrap`, Escape to close, initial focus and focus return. It already had `role="dialog"`, `aria-modal`, `aria-label` and `inert`. |
| `components/global/layout/EducationPlanCurtain.tsx:41,184-204,229-234` | Focus trap, initial focus, Escape (only when `onDismiss` exists) and focus return; `tabIndex={-1}` for the fallback focus target. The title id already existed. |
| `components/pages/docs/DocsGlobalSidebar.tsx:2,549-569,670` | Mobile docs navigation: focus trap, Escape, initial focus and focus return. |
| `components/pages/init/_components/OnlineUsersNav.tsx:35,913-932,1025` | Mobile online-participants panel: focus trap, Escape, initial focus and focus return. |
| `components/global/shared/BaseDrawer.tsx:49-56,112,117,124-136` | The drawer now remembers the trigger before Radix moves focus and restores it on close when the trigger is still connected and visible. The previous `onCloseAutoFocus` always prevented Radix's restore and blurred, dropping keyboard users on `<body>`. This affects every `BaseDrawer` caller. |
| `hooks/use-keyboard-shortcuts.ts:285` | `useFocusTrap` accepts `RefObject<HTMLElement \| null>`, which is what `useRef<HTMLElement>(null)` returns under React 19 types. The hook was unused before this change. |

Radix `Dialog`, `Sheet`, `AlertDialog` and `DropdownMenu` continue to supply
their own focus trap, Escape handling and ARIA.

## 4. Tabs and clickable rows

### 4.1 ServiceHeader tabs (A11Y-03)

`components/pages/projects/$projectId/shared/ServiceHeader.tsx:313-461,537,730-740`

- Route tabs, which is what the shipped `ServiceHeader` callers pass (none
  passes `onTabChange`), render as a labelled `navigation` region with links
  and `aria-current="page"` on the active tab. This is the audit's recommended
  pattern for tabs that change the URL; the previous
  `role="tablist"`/`role="tab"` claimed a tab widget with no panel and left
  every tab in the tab order.
- Arrow keys, Home and End move focus between the tabs, including RTL-aware
  left/right mapping.
- In-page (button) tabs keep the complete ARIA tab widget: `tablist`, `tab`
  with `aria-selected`, generated `id`/`aria-controls`, a roving `tabindex`
  (active tab, or the first tab as a fallback) and a rendered `tabpanel` when a
  caller passes the new `tabPanel` prop. No current caller uses button tabs, so
  no shipped page has a dangling `aria-controls`.
- The two divergent copies of the tab strip were merged. The old non
  `fullWidthBorder` branch silently dropped tab counts; both now render them.

### 4.2 Clickable table rows (A11Y-04)

`components/ui/table.tsx:69-108`

`TableRow` detects an `onClick` and adds `tabIndex={0}`, Enter/Space activation
and a focus-visible ring. This fixes all 36 clickable rows in 33 files at once.
The row keeps its implicit `row` role on purpose: `role="link"` on a `<tr>`
would remove it from the table structure that screen readers use. Keys bubbling
from nested controls are ignored, so checkboxes, buttons and links inside a row
keep their own behaviour. A caller can still override `tabIndex`, `role` or
`onKeyDown`.

Tradeoff left open: the row is keyboard-activatable but is not announced as a
link by screen readers, and there is no link overlay in the first cell.

## 5. Self-hosted route guards (UX-06, coverage rows 1 and 2)

| File:line | Change |
|---|---|
| `routes/_public/projects.$projectId.stores.tsx:1-19` | `beforeLoad` throws a redirect to the project overview when `isCloudProfile()` is false. The layout guard runs before the `stores` and `stores/$appId` child loaders, so no Cloud `apps`/distribution query can start on self-hosted. |
| `routes/domains.continue.tsx:12,29-33` | `beforeLoad` redirects to `/account` when `isCloudProfile()` is false. The redirect happens before `RequireAuth`, `ensurePersonalOrg()` or the buy wizard navigation, so no domain checkout control-plane call is made. |

The redirect is still silent. A "Available on Appwrite Cloud" interstitial or
one-time toast is not implemented.

## 6. Checks performed

No dependency installation was possible, so only static checks ran:

```sh
cd apps/console
grep -rn "ring-ring/" src --include='*.tsx'      # 0 remaining
grep -rn "outline-ring/" src                     # 0 remaining
grep -rn 'role="dialog"' src --include='*.tsx'   # all custom dialogs reviewed
cd ../.. && git diff --check -- apps/console/src docs   # clean
```

Syntax parsing used the `esbuild` binary that ships in
`~/.cache/worker-build/` (it is already on this machine, nothing was
installed): all 59 changed `.ts`/`.tsx` files under `apps/console/src` (the
dictionaries excluded) parse with `--loader=tsx --jsx=automatic`, and
`styles.css` parses with the CSS loader. esbuild parses and strips types; it
does not type-check.

Contrast values were produced by a local Node script implementing OKLCH to
sRGB conversion plus WCAG relative luminance; it is not committed.

Blocker: `bun` is not installed, `apps/console/node_modules` does not exist, and
there is no global `tsc`, `eslint` or `prettier`, so `bun run check`,
`bun run lint`, `bun run format:check`, the i18n audits and Playwright could
not run. No browser verification is claimed.

## 7. Intentionally left open

- **`--border` contrast**: light 1.23:1 and dark 1.10:1 are unchanged. These
  are decorative separators, not control boundaries; changing every table and
  card rule would be a visual redesign. `--input` and `--ring` were fixed
  because they identify controls and focus.
- **Other themes**: only the default light and dark palettes were tuned.
  `crazy`, `stealth`, `premium`, `high-contrast`, `barbie` and `nineties` keep
  their own tokens.
- **Muted text at reduced opacity (A11Y-17)**: 224 `text-muted-foreground/50`
  to `/80` sites remain below 4.5:1. A dedicated subtle-text token plus a
  broad replacement is a separate change.
- **Icon-only controls (A11Y-01)**: the shared controls and the audit's named
  examples are fixed, but the remaining ad-hoc icon buttons in the 160-site
  scan are untouched. No `IconButton` primitive was introduced.
- **Form errors (A11Y-09)**: `FormMessage` still lacks `role="alert"`, and the
  manual creation dialogs still lack `aria-invalid`, `aria-describedby` and
  focus-to-first-error.
- **Dialog descriptions (A11Y-12)**: 12 `DialogContent` and 7 `SheetContent`
  blocks still omit a description.
- **Route-change focus and announcement**: `main` is not focused and no live
  region announces the new route title.
- **`BaseDrawer` `disableAutoFocus` path**: the blur-on-open behaviour is kept
  for drawers that opt out of focus management; those drawers still do not move
  focus into the sheet by design.
- **Blocking curtain Escape**: intentional no-op. Those states have no dismiss
  action; adding Escape would leave the user on a page that cannot function.
- **Route tabs are not a tab widget**: this is deliberate. Only in-page tabs
  use `tablist`/`tab`/`tabpanel`; no current `ServiceHeader` caller uses them.
- **English fallback**: `Sections` (tabs label when the title is not a string)
  renders English in every language. Adding a dictionary entry was out of
  scope; the audit's 400 missing keys are unchanged.
- **Silent profile redirects**: `/stores` and `/domains/continue` still redirect
  without explaining that the feature is Cloud-only.
- **`/projects/$projectId/stores` sidebar entry**: still shown as "soon" in the
  sidebar in debug mode; this change only blocks the route.
- **Runtime proof**: no build, type check, lint, i18n audit, axe scan or manual
  keyboard pass was possible in this environment.