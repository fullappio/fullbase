# Console UI quality: i18n, accessibility and route UX

Read-only audit of `apps/console/src` for translation coverage, accessibility
and route-level UX states. No code, configuration, scenario, RFC or existing
document was changed; this file is the only artifact.

- **Snapshot:** 2026-11-24T22:43Z, `HEAD 6b13f2fa13`, `apps/console` clean
  (`git status --porcelain apps/console` returned nothing). Other processes had
  modified 252 files, mostly under `crates/fullboard/`; that does not affect the
  Console sources audited here.
- **Not run:** Bun is not installed (`bun: not installed`) and
  `apps/console/node_modules` is absent. The Console was not installed, built,
  served or exercised in a browser. This is static source analysis.
- **Contrast:** ratios below are computed from the OKLCH/sRGB tokens in
  `src/styles.css` using WCAG relative luminance. They are token-level
  calculations, not browser or DevTools measurements.
- **No secrets:** no token, key, cookie or environment value is reproduced.

Related documents:

- [`console-api-coverage.md`](console-api-coverage.md) - Console call sites
  against Worker routes.
- [`console-ui-coverage.md`](console-ui-coverage.md) - route inventory, profile
  gates and API status per route.
- [`error-consistency.md`](error-consistency.md) - PHP error contract versus
  Worker error envelope.
- [`sdk-api-coverage.md`](sdk-api-coverage.md) - SDK methods versus Worker.
- [`apps/console/AGENTS.md`](../apps/console/AGENTS.md) - the Console's own
  conventions, quoted below by line number.

## 1. Counts

Static counts, not runtime executions. "Sites" are source occurrences; a shared
helper used by many screens counts once unless stated otherwise.

| Dimension | Count | Evidence |
|---|---:|---|
| UI languages | 3: `en` (source), `he`, `ja` | `src/lib/i18n/active-language.ts:5` |
| Per-language dictionary files | 18 each | `src/lib/i18n/dictionaries/{he,ja}/` |
| Dictionary keys | 15,336 `he` / 15,341 `ja` | dictionary sources |
| `t()` / `translate()` literal sites | 18,629; 8,870 distinct keys | static scan of `src/**` |
| Missing static keys, both languages | 400 | diff `t()` keys against merged dictionaries |
| Missing static keys, per language | 410 `he` / 401 `ja` | same diff |
| Missing sites in Console scope | 320 | project, org, account, global, init, agent, threads |
| Duplicate dictionary keys across domain files | 991 `he` / 992 `ja` | merge-order scan |
| Duplicate keys with conflicting values | 210 `he` / 256 `ja` | same scan |
| Route sources | 512 (507 `.tsx` + 5 `.ts`) | `src/routes/**` |
| Routes with `loader:` | 270 | `src/routes/**/*.tsx` |
| Explicit route `errorComponent` | 2 | `__root`, `projects.$projectId` |
| Explicit route `notFoundComponent` | 7 | route scan |
| Executable route `pendingComponent` | 0 | 3 files only mention it in comments |
| Route head calls with English `pageTitle()` | 269 | `src/routes/**/*.tsx` |
| Empty-state render sites | 179 (118 filter-aware) | `<EmptyState>` / `hasFilters` |
| Components with an early-return loading spinner | 89 | project pages, static heuristic |
| `DialogContent` / `SheetContent` | 325 / 10 | UI primitives |
| Dialog / sheet without a description block | 12 / 7 | static block scan |
| Raw `role="dialog"` | 8 | custom drawers and curtains |
| `FullScreenCurtain` render sites | 9 | shared blocking curtains |
| Icon-only `Button`/`button` with no accessible name | 160 | conservative scan |
| `CopyableId` render sites | 148 | shared ID control |
| `TableRow` with `onClick` under projects | 36 in 33 files | clickable rows |
| `role="tablist"` / `role="tab"` / `role="tabpanel"` | 15 / 21 / 1 | custom and Radix tabs |
| `TableHead` / `scope="col"` / `TableCaption` | 722 / 3 / 0 | tables |
| `aria-invalid` / `aria-describedby` in pages | 43 / 2 | `src/components/pages/**` |
| `aria-live` / `role="alert"` / `aria-busy` | 24 / 12 / 27 | all `src/**` |
| `aria-current` / `aria-pressed` / `aria-expanded` | 19 / 73 / 47 | all `src/**` |
| Focus ring contrast | 1.36:1 light, 2.33:1 dark | `--ring` token |
| Input border contrast | 1.23:1 light, 1.28:1 dark | `--input` token |
| `vh` layout violations | 0 | no `h-screen`, `min-h-screen`, `100vh` |
| RTL physical/logical mix | 50 `start-1/2` + `-translate-x-1/2`; 30 fixed bulk bars | static scan |
| Automated a11y / i18n CI gate | 0 | `.github/workflows/console.yml` |

The 400 missing keys are roughly 4.5% of the 8,870 distinct static keys. They are
concentrated in newer surfaces (OAuth consent, analytics, firewall, reviews,
account applications, Git settings), not spread evenly across the product.

## 2. Reference conventions versus implementation

The Console conventions are in [`apps/console/AGENTS.md`](../apps/console/AGENTS.md).

| Convention | Reference | Result |
|---|---|---|
| Every static key must have a translation | `AGENTS.md:1525` ("missing count must be 0") | **Fail**: 400 keys missing in both languages, 410 `he`, 401 `ja` |
| All user-facing copy is wrapped in `t()` | `AGENTS.md:499`, `AGENTS.md:1446` | **Partial**: Init, cache and community screens still have literal copy; route titles are English |
| No individual page loaders | `AGENTS.md:473` | **Fail**: 89 project components replace the page with a spinner on an uncached query |
| No `pendingComponent` on list/tab/detail routes | `AGENTS.md:477`, `AGENTS.md:776` | **Pass**: 0 executable `pendingComponent`; 3 files only document why they omit it |
| No `vh` units | `AGENTS.md:516` | **Pass**: no `h-screen`, `min-h-screen` or `100vh` |
| Dialog title and description | `AGENTS.md:152` | **Partial**: 12 of 325 `DialogContent` and 7 of 10 `SheetContent` have no description |
| Cloud/self-hosted profile gating | `AGENTS.md:1127` | **Pass for gating**; some direct-URL redirects are silent (see UX-06) |
| Language quality audits before merge | `AGENTS.md:1525`, `package.json:55-56` | Scripts exist, but no workflow runs them |
| Accessibility conventions | none documented | **Gap**: no a11y section, lint rule or test gate in `AGENTS.md` |

Strengths worth keeping: logical CSS properties dominate RTL-sensitive layout
(318 `ms-*`, 290 `me-*`, 52 `ps-*`, 39 `pe-*`, 12 `border-s`, 30 `border-e`
against 3 `ml-*`, 9 `mr-*`, 1 `pr-*`); Radix supplies focus traps and ARIA for
the standard `Dialog`, `Sheet`, `AlertDialog`, `Popover` and `DropdownMenu`
primitives; `ConfirmActionDialog` restores focus to the trigger; the console has
a skip link and a `tabIndex={-1}` `main`; 225 of 227 `<img>` elements have an
`alt`; and the route tree has no `vh`-based layouts.

## 3. Internationalization

### 3.1 What exists

- English is the source of truth. Shell copy lives in
  `src/lib/i18n/messages/en.ts`; everything else is an inline English string
  wrapped in `t()`.
- Hebrew and Japanese dictionaries are merged per language from 18 domain
  files under `src/lib/i18n/dictionaries/{he,ja}/`. The merged map is keyed by
  the exact English string; unknown keys fall back to English
  (`src/lib/i18n/translate.ts:20-23`).
- Dictionaries load on demand (`src/lib/i18n/dictionaries/load.ts:60-86`) so
  the 3 MB of source does not enter the English first-load graph.
- `PageDirectionProvider` derives RTL from `he` and applies the Radix
  direction context (`src/lib/layout/page-direction.tsx:20-42`).
- The Appwrite SDK is configured with the active language
  (`src/lib/appwrite/sdk.ts:304-314`), so the Worker receives
  `X-Appwrite-Locale`.
- Dates, relative time, day-picker and full-digit numbers have locale helpers in
  `src/lib/i18n/date-format.ts` and `src/lib/i18n/relative-time.ts`.

### 3.2 Coverage and missing strings

| Area | Missing in `he` | Missing in `ja` | Example |
|---|---:|---:|---|
| OAuth2 consent | 33 | similar | `OAuth2ConsentCard.tsx:329` `t('view your identity')` |
| Analytics traffic split | 22 | similar | `TrafficSplit.tsx:228` `t('Humans')` |
| Change-plan wizard | 13 | similar | `ChangePlanWizardFullscreen.tsx` |
| Site analytics card | 13 | similar | `SiteAnalyticsCard.tsx:412-489` |
| Analytics export menu | 13 | similar | `ExportMenu.tsx` |
| Review credits | 9 | similar | `Credits.tsx` |
| Firewall conditions | 8 | similar | `ConditionsBuilder.tsx:208-400` |
| Account switcher | 8 | similar | `ConsoleAccountSwitcherDialog.tsx:159` `t('Could not load your accounts.')` |
| Account applications | 7 | similar | `Applications.tsx:122-130` |
| Git silent mode (sites/functions) | 7 each | similar | `sites/settings/GitSilentModeCard.tsx`, `functions/GitSilentModeCard.tsx` |

These screens fall back to English at runtime, so a Hebrew or Japanese user sees
a mixed-language page. The OAuth consent screen is the highest-impact case: the
missing strings are permission descriptions and scope actions
(`OAuth2ConsentCard.tsx:329-344`, `:490`, `:532`, `:579`, `:643-671`, `:709-712`,
`:738`, `:841-869`, `:943-946`, `:1013-1014`).

The account switcher is the second visible case: every error and the empty state
are English-only in both dictionaries (`ConsoleAccountSwitcherDialog.tsx:102`,
`:116`, `:129`, `:159`, `:163`, `:205`, `:227`, `:239`).

### 3.3 Hardcoded text that bypasses `t()` entirely

The static JSX text scan found 223 literal text nodes, but most are exempt code
samples, the UI-components demo, docs prose, debug panels or marketing mock
data. At least 19 are on shipped screens:

| Screen | String | Location |
|---|---|---|
| Init community | `Live presence` | `src/components/pages/init/_components/InitGlobalCommunitySection.tsx:73` |
| Init reactions | `React to Init` | `src/components/pages/init/_components/InitReactionsBar.tsx:45` |
| Init locked day | `Coming soon` | `src/components/pages/init/_components/LockedDayDetailCard.tsx:48` |
| Init schedule | `Coming soon` | `src/components/pages/init/_components/EventSchedule.tsx:52` |
| Init ticket | `Claim your ticket` | `src/components/pages/init/ticket/View.tsx:52` |
| Init ticket customizer | `Your stack` | `src/components/pages/init/_components/InitTicketCustomizeDrawer.tsx:89` |
| Init online panel | `Loading online participants` | `src/components/pages/init/_components/OnlineUsersNav.tsx:714` |
| Init online panel | `Who's online` | `src/components/pages/init/_components/OnlineUsersNav.tsx:1010` |
| Cache console | `Cache target`, `Database scope`, `Project ID`, `Collection ID`, `Document ID` | `src/components/pages/cache/ClearCachePanel.tsx:156-291` |
| Community threads | `Join the discussion`, `No threads yet.`, `Get premium support`, `Share on X`, `Share on LinkedIn` | `src/components/pages/threads/ThreadDetailView.tsx:139`, `AuthorView.tsx:109`, `_components/ThreadsPreFooter.tsx:19`, `_components/ThreadShareActions.tsx:109-128` |
| OAuth promo illustration | `Choose an account` | `src/components/global/shared/NativeOAuthPromoCover.tsx:347` |

Shared primitives also ship English-only strings:

- Every dialog close button says `Close` in English:
  `src/components/ui/dialog.tsx:103`, `src/components/ui/sheet.tsx:96`.
- The fullscreen loader uses `aria-label="Loading"` without `role` or
  `aria-live`: `src/components/ui/loader.tsx:136`.
- The migration detail drawer pluralizes and displays raw API keys without
  `t()`: `src/components/pages/projects/$projectId/settings/migrations/MigrationDetailsDrawer.tsx:33-36`,
  `:199`, `:389`.

### 3.4 Correctness risks

**I18N-01 · High · console-wide missing translations.** 400 static keys are
absent from both languages (410 `he`, 401 `ja`). The convention requires zero
(`AGENTS.md:1525`). Fix: add the missing keys to the matching domain files, then
add a coverage script that merges each dictionary and diffs it against every
`t('...')` literal (the workflow is described in `AGENTS.md:1525`, but is
manual today).

**I18N-02 · High · conflicting duplicate translations.** The merge order in
each `dictionaries/<lang>/index.ts` decides which value wins, and 210 `he` /
256 `ja` keys have different translations in different files. Examples:

- `Name is required`: `he/project-misc.ts:19` = `נדרש שם`, while
  `he/databases.ts:776`, `he/organizations.ts:733`, `he/auth-storage.ts:770`
  = `שם הוא שדה חובה`.
- `Are you sure you want to delete`: `he/sites.ts:40` omits the trailing
  `את`, unlike five other files.
- `Copy ID`: `ja/sites.ts:244` = `ID のコピー`, while
  `ja/shared-ui.ts:93` and most other files = `ID をコピー`.

The same English key can therefore render differently depending on the last
spread in `index.ts`. Fix: keep one value per key, move shared keys to
`shared-ui.ts`, and add a test that fails when merged values differ.

**I18N-03 · Medium · route titles and document language.** 269 route `head`
calls use `pageTitle('Storage')`-style English strings
(`src/lib/utils/page-title.ts:32-34`). `RootDocument` always renders
`<html lang="en">` (`src/routes/__root.tsx:676`), and the app has no `hreflang`
links. A Hebrew browser tab and a crawler both see English. Fix: use
`translate()` in `pageTitle()` call sites (it works outside React), and set
`lang`/`dir` server-side from the locale preference or `Accept-Language`; add
`hreflang` only if localized marketing URLs exist.

**I18N-04 · Medium · language selection is debug-only.** The only language
picker is Debug menu > Settings > Language
(`src/components/global/providers/DebugMenu.tsx:1351-1399`). There is no
Account setting and no `navigator.languages` fallback:
`resolveLanguagePreference()` only accepts a stored override and otherwise
returns `en` (`src/lib/i18n/active-language.ts:12-19`). A Hebrew-browser user
gets English until they discover a hidden debug gesture. Fix: add a Language
setting to account preferences, detect `navigator.languages` on first visit,
and persist the choice in a cookie so SSR can use it.

**I18N-05 · Medium · pluralization and unit formatting.** `getEntityLabel()`
capitalizes a raw API key and appends an English `s`
(`MigrationDetailsDrawer.tsx:33-36`), producing `smtp`/`smtps` or
`auth-methodss`, and the result is rendered without `t()` (`:389`). Analytics
`formatNumber()`/`formatDuration()` emit `K`, `M`, `m` and `s` literally
(`src/components/pages/projects/$projectId/analytics/_components/format.ts:10-47`).
`BlockCard` uses `formatDistanceToNowStrict` without a locale
(`src/components/pages/blocks/BlockCard.tsx:25-36`). Fix: use the existing
`RESOURCE_TYPE_LABELS` singular/plural pairs with `t()`, localize duration and
compact-number units, and pass `getDateFnsLocale()`.

**I18N-06 · Low · dictionary load can flash English.** `translateText()` returns
English while the dictionary promise is pending
(`src/lib/i18n/translate.ts:20-23`); the debug menu applies the language before
`ensureLanguageDictionary()` resolves. Fix: await the dictionary before applying
the override, or show a small pending state instead of rendering half-English.

**I18N-07 · Low · fragment-built sentences.** OAuth consent composes sentences
from translated fragments plus an app name:
`OAuth2ConsentCard.tsx:336-344`, `:643-671`, `:709-712`. This cannot preserve
grammar in Hebrew or Japanese. Fix: author complete sentence keys with the
dynamic values between full segments, and use `bdi` around app names.

**I18N-08 · Low · locale assumptions in error formatting.** The comment at
`src/lib/utils/error-formatting.ts:291` says the API message is already
localized because the SDK sends the locale. The PHP reference does not localize
error messages, and the Worker only localizes `locale`/email data. Dynamic error
text therefore stays English while the fallback copy is translated. Fix: either
localize error messages in the Worker or correct the comment/behaviour and keep
dynamic messages in English by policy (the latter is what
`AGENTS.md:1479` says).

**I18N-09 · Low · unused dictionary debt.** 6,893 keys exist in the merged `he`
dictionary that no static `t()` literal references. Some are used through
variables and some are marketing-only, but the ratio makes review hard. Fix:
generate a coverage report and delete or justify dead keys in batches.

## 4. Accessibility

### 4.1 Landmarks, headings and skip navigation

- `ConsoleLayout` has a skip link and `<main id="main-content" tabIndex={-1}>`
  (`src/components/global/layout/ConsoleLayout.tsx:214`, `:241`). Good.
- `AuthFlowShell` renders a `div` root and no `<main>` landmark
  (`src/components/global/auth/AuthFlowShell.tsx:68`), so the 16 auth routes have
  no main landmark. Fix: use `<main>` or add `role="main"`.
- There is no route-change focus or announcement. `document.title` is updated by
  `ContextualDocumentTitle` (`src/routes/__root.tsx:402-408`), but focus stays on
  the clicked link and no live region announces the new page. Fix: on pathname
  change, focus the `main` element (already `tabIndex={-1}`) or the new `h1`, and
  announce the route title through a polite live region.
- The fullscreen loader is a plain `div` with `aria-label="Loading"` and no role
  (`src/components/ui/loader.tsx:131-137`). `aria-label` on a generic div is not
  reliably exposed. Fix: `role="status"`, `aria-live="polite"`, and a translated
  label.

### 4.2 Names, roles and semantic controls

- **A11Y-01 · High · icon-only controls without a name.** A conservative scan
  finds 160 `Button`/`button` elements whose only child is an icon and which
  have no `aria-label`, `aria-labelledby` or `title`. Examples:
  - Import/export in the service header:
    `src/components/pages/projects/$projectId/shared/ServiceHeader.tsx:627-655`
    (tooltip text is not an accessible name).
  - Previous/next execution arrows:
    `src/components/pages/projects/$projectId/functions/ExecutionDetailsDrawer.tsx:546-559`.
  - Info icons in realtime charts:
    `src/components/pages/projects/$projectId/realtime/charts/ChannelsChart.tsx:192`.
  - Back arrows in detail headers:
    `src/components/pages/projects/$projectId/storage/BucketDetail.tsx:318`.
  Fix: introduce an `IconButton` that requires a label prop and renders either
  `aria-label` or an `sr-only` span; audit the 160 sites.

- **A11Y-02 · High · `CopyableId` has no accessible action.** The shared control
  is a `<button>` whose accessible name is only the ID text
  (`src/components/global/shared/CopyableId.tsx:93-100`); a screen reader
  announces `abc123 button` without "copy". It is used 148 times. Fix: add
  `aria-label={t('Copy ID')}` (or include the ID after the action) and keep the
  visible ID as `title`/description.

- **A11Y-03 · High · custom tabs are not a complete tab widget.**
  `ServiceHeader` renders `role="tablist"` and `role="tab"` but no
  `aria-controls`, no `tabpanel`, no roving `tabIndex`, and no arrow-key
  handler (`src/components/pages/projects/$projectId/shared/ServiceHeader.tsx:322`,
  `:340-355`, `:366-380`). Every tab is in the tab order and there is no panel
  relationship. Fix: for route tabs use `<nav>` with links and
  `aria-current="page"`; for real tabs use Radix `Tabs` or implement
  `aria-controls`, `tabIndex={selected ? 0 : -1}` and Arrow/Home/End handling.

- **A11Y-04 · High · clickable table rows have no keyboard path.**
  There are 36 `TableRow` `onClick` handlers in 33 project files. Navigation rows
  such as webhooks (`src/components/pages/projects/$projectId/settings/Webhooks.tsx:264-267`)
  only open on pointer click; there is no `tabIndex`, role, link or key handler.
  Fix: make the first cell a real link that covers the row, or add
  `tabIndex={0}`, `role="link"`, `onKeyDown` for Enter/Space and a visible focus
  ring. Keep row-level buttons and links from also firing the row action.

- **A11Y-05 · Low · active sidebar item has no `aria-current`.**
  Sidebar links add `data-nav-item` and an active class but no
  `aria-current="page"` (`src/components/global/layout/Sidebar.tsx:552-563`).
  The header already does this (`Header.tsx:323`). Fix: add
  `aria-current={isActive ? 'page' : undefined}`.

- **A11Y-06 · Low · table header scope and caption.** 722 `TableHead` elements,
  3 `scope="col"` and 0 `TableCaption` (`src/components/ui/table.tsx:74-91`).
  Simple tables often infer columns, but the spreadsheet and cross-tab tables
  need explicit scope/caption. Fix: add `scope="col"` by default in the
  `TableHead` primitive and add `aria-label` or a visually hidden caption to
  complex tables.

- **A11Y-07 · Low · labels not tied to group controls.** 257 `Label` elements
  have no `htmlFor`; many wrap an input, but group labels are not associated
  with their `RadioGroup`/custom select. Examples:
  `src/components/pages/organizations/$orgId/overview/InviteMembers.tsx:383`
  ("Access" above a `RadioGroup`), and
  `src/components/pages/organizations/$orgId/overview/CreateProjectDialog.tsx:352`
  ("Region" above a custom select). Fix: use `aria-labelledby` on the group or
  wrap the group in a labelled `fieldset`.

- **A11Y-08 · Low · required asterisks are read as "star".** 130 required
  markers are `<span className="text-destructive">*</span>` with no
  `aria-hidden` and no `aria-required` (for example
  `CreateBucket.tsx:113-114`, `CreateWebhook.tsx:184`). `required` is present on
  449 inputs, which is good, but the asterisk is noise. Fix: `aria-hidden` on the
  marker and rely on the native `required` attribute.

### 4.3 Form validation and announcements

- `FormMessage` renders a `<p>` with no `role="alert"` or `aria-live`
  (`src/components/ui/form.tsx:126-140`), so react-hook-form errors change
  visually but are not announced.
- `FormControl` correctly sets `aria-invalid` and `aria-describedby`
  (`src/components/ui/form.tsx:100-116`), but only 6 `FormMessage` render sites
  exist.
- Only 43 `aria-invalid` and 2 `aria-describedby` usages exist in
  `src/components/pages` (602 `<Input>` elements).
- 23 files manage errors manually with `setErrors`/`fieldErrors`; 17 of them
  have neither `aria-invalid` nor `role="alert"`. The representative case is
  `CreateBucket`:
  `src/components/pages/projects/$projectId/storage/_components/CreateBucket.tsx:120-145`.
  The error `<p>` has no id, the input has no `aria-invalid`/`aria-describedby`,
  and submit failure leaves focus on the button. The same pattern appears in
  `ApiKeyDrawer.tsx:276-281`, `CreateWebhook.tsx:184-205`,
  `CreateProjectDialog.tsx`, `UploadFileDialog.tsx`, `CreateTable.tsx`,
  `CreateDatabase.tsx`, `Index.tsx` (documents/tables/vectors) and the legacy
  `CreateBucket`/`UploadFile` duplicates.

**A11Y-09 · High · manual creation dialogs do not announce validation errors.**
Fix: use `FormField`/`FormMessage` (and give `FormMessage` `role="alert"`), or
wire `aria-invalid`, `aria-describedby`, `aria-errormessage` and focus the first
invalid control on submit.

### 4.4 Dialogs, drawers, focus traps and focus return

Radix primitives handle focus trapping for 325 dialogs, 10 sheets and 11 alert
dialogs. The problems are the custom surfaces and focus return:

- **A11Y-10 · High · raw dialogs and curtains are not modal.** 8 raw
  `role="dialog"` elements exist. Several lack a focus trap, an initial focus,
  Escape handling and/or an accessible name:
  - `CsvImportBox` error dialog: `role="dialog"`, no label, no trap, Escape only
    works if focus is already inside
    (`src/components/global/csv-migrations/CsvImportBox.tsx:174-190`).
  - Mobile console sidebar: `role="dialog"`, `aria-modal`, `inert` when closed,
    but no trap, Escape or focus return
    (`src/components/global/layout/Sidebar.tsx:728-735`).
  - Init online panel: same pattern
    (`src/components/pages/init/_components/OnlineUsersNav.tsx:1004-1011`).
  - Docs mobile sidebar: same pattern
    (`src/components/pages/docs/DocsGlobalSidebar.tsx:649-654`).
  - Education plan curtain: `aria-labelledby` but no trap and no Escape
    (`src/components/global/layout/EducationPlanCurtain.tsx:203-208`).
  - When `role="dialog"` is passed (for example `PasswordBreachCurtain`),
    `FullScreenCurtain` sets `aria-modal` but renders its `<h1>` without an id or
    `aria-labelledby`
    (`src/components/global/shared/FullScreenCurtain.tsx:38-59`), so the dialog
    has no accessible name. Most of the nine curtains pass no role at all.
  Fix: replace these with Radix `Dialog`/`Sheet`; otherwise call the existing
  `useFocusTrap` hook (`src/hooks/use-keyboard-shortcuts.ts:285`, currently
  unused), add Escape and return focus to the trigger, and give every dialog a
  labelled title.

- **A11Y-11 · Medium · `BaseDrawer` drops focus on close.** Its
  `onCloseAutoFocus` calls `preventDefault()` and blurs the active element
  instead of restoring the trigger
  (`src/components/global/shared/BaseDrawer.tsx:110-115`). 50 drawers use it, so
  keyboard users land on the document body after closing any drawer. Fix: capture
  the trigger element on open and restore it on close; keep the
  `disableAutoFocus` path only for the cases that genuinely need it.

- **A11Y-12 · Low · missing dialog descriptions.** 12 of 325 `DialogContent`
  and 7 of 10 `SheetContent` blocks have no description; Radix then warns and
  screen readers get only the title. Examples:
  `src/components/pages/projects/$projectId/sites/_components/VerifyDomain.tsx:81`,
  `src/components/pages/projects/$projectId/settings/domains/ViewLogs.tsx:37`.
  Fix: add `DialogDescription`/`SheetDescription`, or pass
  `aria-describedby={undefined}` deliberately and explain why.

### 4.5 Keyboard navigation

- `Sidebar` supports ArrowUp/ArrowDown/j/k/Home/End on `[data-nav-item]`
  (`src/components/global/layout/Sidebar.tsx:428-458`). Good.
- The shared navigation hook has an arrow-navigation helper
  (`src/hooks/use-keyboard-shortcuts.ts:331+`), but `useFocusTrap` is never
  called.
- Six `role="button"` divs implement Enter/Space correctly (for example
  `OverviewListCard.tsx:246-260`, `DowngradeResourceValidation.tsx:823-834`,
  `BreakdownRow.tsx:72-91`). Those are acceptable.
- The gap is the 36 clickable table rows and the custom tabs above. Buttons with
  visible text, dropdowns, selects, switches and checkboxes come from Radix and
  are keyboard-operable.

### 4.6 Live regions and async feedback

- 24 `aria-live` regions and 12 `role="alert"` regions exist, concentrated in
  init, activity, usage and connection screens. Most list refresh and route
  loading has no announcement.
- 27 `aria-busy` uses exist, but `main` is never marked busy during a route
  transition. Combined with `defaultPendingMs: Infinity`
  (`src/router.tsx:69-70`), a slow navigation has no visible or announced
  progress after the initial page load.
- Sonner handles toast announcements, but its region label is library-defined
  English; the `Toaster` itself is direction-aware
  (`src/components/ui/sonner.tsx:40-60`).

### 4.7 Colour contrast tokens

Default themes from `src/styles.css`. Ratios are calculated, not measured.

| Pair | Light | Dark | Requirement | Verdict |
|---|---:|---:|---|---|
| `--foreground` on `--background` | 19.9:1 | 16.8:1 | 4.5:1 text | Pass |
| `--muted-foreground` on `--background` | 4.83:1 | 6.67:1 | 4.5:1 text | Pass |
| `--destructive` as text on background | 4.76:1 | **1.74:1** | 4.5:1 text | **Fail in dark** |
| `--destructive` background + white | 4.77:1 | 13.4:1 | 4.5:1 text | Pass |
| `--brand-cta` `#fd366e` + white | **3.54:1** | **3.54:1** | 4.5:1 text | **Fail** |
| `--brand-cta` `#f02e65` + white | **3.97:1** | **3.97:1** | 4.5:1 text | **Fail** |
| Success badge `emerald-600` on `emerald-500/10` | **3.43:1** | 7.89:1 | 4.5:1 at 12px | **Fail in light** |
| Warning badge `amber-600` on `amber-500/10` | **2.95:1** | 8.88:1 | 4.5:1 at 12px | **Fail in light** |
| Error badge `red-600` on `red-500/10` | **4.24:1** | 5.76:1 | 4.5:1 at 12px | **Fail in light** |
| Info badge `slate-600` on `slate-500/10` | 6.70:1 | 6.19:1 | 4.5:1 | Pass |
| `--border` on background | 1.23:1 | 1.10:1 | 3:1 non-text | **Fail** |
| `--input` border on background | 1.23:1 | 1.28:1 | 3:1 non-text | **Fail** |
| `--ring` on background | 1.36:1 | 2.33:1 | 3:1 focus | **Fail** |
| `outline-ring/50` composite | about 1.17:1 | about 1.5:1 | 3:1 focus | **Fail** |
| `text-muted-foreground/60` | 2.32:1 | 3.24:1 | 4.5:1 text | **Fail** |
| `text-muted-foreground/80` | 3.28:1 | 4.74:1 | 4.5:1 text | **Fail in light** |

**A11Y-13 · High · dark theme error text is unreadable.** `--destructive` is
`oklch(0.396 0.141 25.723)` in dark (`src/styles.css:251`) and is used as a text
colour in 337 places, 221 under `src/components/pages/projects`. The default
theme is dark (`THEME_SCRIPT` in `src/routes/__root.tsx:120-150`), so
`FormMessage` (`src/components/ui/form.tsx:132`), error labels and error cards
render at 1.74:1. Fix: add a dedicated text token (for example
`--destructive-text: var(--destructive-foreground)` in dark, which is 4.59:1) and
use it for text/icons; keep the dark red for filled destructive buttons.

**A11Y-14 · High · primary brand CTA fails contrast.** `--brand-cta` is
`#fd366e` with white text (`src/styles.css:686-687`), used by 114
`variant="brandCta"` call sites. White on pink is 3.54:1; the alternate
`#f02e65` is 3.97:1. Both are below 4.5:1 at the button's 14px medium text. Fix:
darken the CTA background to at least 4.5:1 with white, or use a dark
foreground; validate the chosen pair for both themes.

**A11Y-15 · High · focus indicators are below 3:1.** `--ring` is
`oklch(0.898 0.004 286.286)` in light (1.36:1 on white) and
`oklch(0.448 0.015 285.786)` in dark (2.33:1), and the global rule applies
`outline-ring/50` (`src/styles.css:709`), halving the contrast again.
`Button` and `Input` use `focus-visible:ring-ring/50`
(`src/components/ui/button.tsx:8`, `src/components/ui/input.tsx:11-12`). Input
borders use `--input`, which is 1.23:1 light and 1.28:1 dark, below the 3:1
non-text requirement. Fix: use a ring token at 3:1 or more, render it at full
opacity with a 2px offset, and give input boundaries a 3:1 token.

**A11Y-16 · Medium · status badge text fails in light.** `Badge` success,
warning and error variants use `text-emerald-600`, `text-amber-600` and
`text-red-600` on a 10% tinted background
(`src/components/ui/badge.tsx:22-29`). At 12px these are 3.43:1, 2.95:1 and
4.24:1. Fix: use the 700-level text colours (or a darker custom token) for
light mode and keep the 400-level colours for dark.

**A11Y-17 · Medium · opacity modifiers push secondary text below 4.5:1.**
224 usages of `text-muted-foreground/50`, `/60`, `/70` or `/80` exist. At 60%
the light ratio is 2.32:1 and at 80% it is 3.28:1. Examples:
`src/components/pages/projects/$projectId/sites/View.tsx:907,1089`,
`src/components/pages/projects/$projectId/sites/SiteDeployments.tsx:808`.
Fix: use a `--muted-foreground-subtle` token that still meets 4.5:1; reserve
opacity for disabled or decorative content.

**A11Y-18 · Low · the dialog close label is English-only.** Every dialog and
sheet renders `<span className="sr-only">Close</span>`
(`src/components/ui/dialog.tsx:103`, `src/components/ui/sheet.tsx:96`). Fix:
translate it through `useT()` or accept a `closeLabel` prop.

### 4.8 RTL support

- Hebrew sets `dir="rtl"` and Radix portals receive the page direction
  (`src/lib/layout/page-direction.tsx:20-42`). Code, `kbd`, Monaco, `<pre>` and
  `.force-ltr` are explicitly isolated (`src/styles.css:30-85`). This is good.
- **A11Y-19 · Medium · logical start plus physical translate breaks
  centring.** 50 elements use `start-1/2 -translate-x-1/2`; 30 of them are fixed
  bulk-action bars such as
  `src/components/pages/projects/$projectId/sites/Deployments.tsx:1281-1282`.
  In RTL, `start` is `right: 50%`, but the translate remains physical left, so
  the bar is shifted by its full width instead of centred. Fix: use
  `left-1/2 -translate-x-1/2` for physical centring, or add an RTL variant
  (`rtl:translate-x-1/2`), and test at 320px.
- **A11Y-20 · Low · pagination is forced LTR.** The "Page x of y" block sets
  `dir="ltr"` (`src/components/global/shared/Pagination.tsx:361-368`), so
  translated Hebrew labels are laid out in an LTR box. Fix: use the page
  direction and isolate only the numeric value with `<bdi>`.
- **A11Y-21 · Low · the page-direction debug override is ineffective.**
  `PageDirectionProvider` always derives the direction from the language and
  rewrites the stored override (`src/lib/layout/page-direction.tsx:24-36`), so
  choosing RTL while English is never reflected. Fix: use
  `pageDirection` from the override as the effective direction, and only seed it
  when the language changes.

### 4.9 Responsive layouts

- No `h-screen`, `min-h-screen` or `100vh`; the layout uses `100dvh`
  (`src/components/global/layout/Sidebar.tsx:723`,
  `src/components/global/shared/BaseDrawer.tsx:89`). Good.
- 72 `overflow-x-auto` wrappers and horizontal-scrolling service tabs
  (`ServiceHeader.tsx:318`) cover wide tables.
- **UX-05 · Medium · fixed 400px bulk bars overflow small screens.** 29
  `min-w-[400px]` bars exist; 30 fixed bottom bars use
  `fixed bottom-4 start-1/2` (`sites/Deployments.tsx:1281`). On a 320px or 360px
  viewport the bar is wider than the screen and can be clipped. Fix:
  `w-[calc(100%-2rem)] min-w-0 max-w-md` and a responsive column layout.
- 722 fixed `w-[Npx]` and 150 `min-w-[Npx]` utilities exist, mostly table
  columns and editor panels. Spot checks show table wrappers, but the
  spreadsheet and connection panels should be checked at 360px.
- The viewport allows zoom (`maximum-scale=5` in `src/routes/__root.tsx:234-237`).

## 5. Route-level UX states

### 5.1 Inventory

| State | Count | Notes |
|---|---:|---|
| Route sources | 512 | 507 `.tsx` + 5 `.ts` |
| `loader` | 270 | 221 under `_public`, 34 marketing, 6 auth |
| `beforeLoad` | 121 | redirects/validation, not data |
| `validateSearch` | 102 | URL-backed filters/pagination |
| Explicit `errorComponent` | 2 | root and project layout |
| Root shell `CatchBoundary` | 1 | `RootShellCatchBoundary.tsx:31` |
| `notFoundComponent` | 7 | plus default `NotFound` |
| `pendingComponent` | 0 executable | 3 comment-only references |
| `EmptyState` | 179 | 118 distinguish filters from empty |
| `Skeleton` usage | 367 | mostly charts and lists |
| `isError` usage | 321 | but no shared inline error component |
| `error` destructured from queries | 250 | many are ignored |
| Early-return page spinner | 89 | project components |
| `Loading...` strings | 53 | many are page-level fallbacks |

`docs/console-ui-coverage.md` counts 3 files under "pendingComponent"; at this
snapshot all three only contain comments explaining why they omit it
(`...collections.$collectionId.documents.tsx:50`,
`...tables.$tableId.documents.tsx:48`, `...tables.$tableId.rows.tsx:53`). The
executable route-level pending count is 0.

### 5.2 Loading

- **UX-01 · Medium · 89 components still replace the page with a spinner.**
  Examples: `src/components/pages/projects/$projectId/auth/users/View.tsx:344-348`,
  `src/components/pages/projects/$projectId/functions/Overview.tsx:55-66`,
  `src/components/pages/projects/$projectId/settings/Overview.tsx:749`.
  These fire whenever the query is not cached (deep link, refresh, cache miss)
  and contradict "No individual loaders" (`AGENTS.md:473`) and the "stay on the
  current page" rule. Fix: render the previous data plus `aria-busy`, use
  skeletons inside the panel, or pass loader data as `initialData` as the
  detail-page convention requires (`AGENTS.md:900-950`).
- **UX-02 · Medium · no navigation progress or `aria-busy`.** The router
  deliberately has no pending UI (`defaultPendingMs: Infinity`,
  `defaultPendingComponent: () => null` in `src/router.tsx:65-70`). That is
  correct for avoiding flashes, but a slow loader now gives zero feedback. Fix:
  a top progress bar driven by `useRouterState({ select: (s) => s.isLoading })`
  and `aria-busy` on `main`; do not reintroduce route-level `pendingComponent`.
- The fullscreen loader covers only the initial load and is not announced (see
  section 4.1). `Loading...` strings are translated but often full-page.

### 5.3 Error states

- The root error boundary (`src/components/error/Component.tsx`) is strong: it
  distinguishes offline, stale chunk, project not found, access denied and
  generic errors, translates its copy, offers retry/back/home, and reports to
  Sentry. The project route has a dedicated shell-preserving error component
  (`src/routes/_public/projects.$projectId.tsx:201-219`).
- **UX-03 · Medium · list queries often turn errors into empty states.** The
  storage index destructures only `data` from `bucketsQueryOptions` and defaults
  `total` to 0 (`src/components/pages/projects/$projectId/storage/View.tsx:39`);
  a 403/500 therefore renders "create your first bucket" at `:121-125`. The same
  pattern exists in `src/components/pages/organizations/$orgId/apps/View.tsx:34,77`
  and `src/components/pages/projects/$projectId/settings/Domains.tsx:96,164`.
  Fix: destructure `error`, render an inline error state with Retry and the
  request ID, and only show the first-run empty state when `!error`.
- **UX-04 · Medium · no nested error boundaries.** Only one `CatchBoundary`
  exists (the root shell). A render error in one overview card or chart replaces
  the whole route or project shell. Fix: wrap risky dashboard/list widgets in a
  small error boundary that keeps the rest of the page usable.
- There is no shared inline query-error component. `VcsInstallationErrorState`
  is the only specialised one; every other screen invents its own toast/card.
  Fix: a shared `QueryErrorState` with retry, error code and localized fallback.
- 53 `Loading...` strings and 250 destructured `error` values make error handling
  inconsistent; the UI often shows a toast for mutations but no retry for
  queries.

### 5.4 Empty states

- 179 `EmptyState` usages; 118 pass `hasFilters`, so most lists distinguish
  "nothing exists" from "no results". This is a real strength.
- Some first-run states are incorrect when the query fails (UX-03).
- Detail screens often use inline text instead of the shared `NotFound` panel:
  `src/components/pages/projects/$projectId/functions/Overview.tsx:66`
  (`Function not found`) has no back/home action. Fix: reuse a shared
  not-found panel with a route back link.

### 5.5 Not-found

`NotFound` builds the correct console, marketing or docs shell and is
translated (`src/components/error/NotFound.tsx:1-160`). 7 routes set
`notFoundComponent`; the rest use the router default. The gap is consistency in
detail views (inline strings) rather than a missing global fallback.

### 5.6 Profile gates

The profile matrix is in `src/lib/console-profiles.ts:150-266`.

| Feature | Cloud | Self-hosted | Gate |
|---|---|---|---|
| Billing, compliance, affiliates | on | off | `features.*` |
| Usage stats | on | on | `features.usageStats` |
| Activity logs | on | off | `features.activity` |
| Org roles / multi-tenancy | on | off | `features.orgRoles`, `multiTenancy` |
| Account MFA, identities, OAuth | on | off | `features.account*` |
| Dedicated PostgreSQL/MySQL, domains, marketplace, apps | on | off | `isCloudProfile()` |
| Analytics, videos, reviews, alerts, project environments | off | off | debug flags only |
| Notifications center | off | off | `features.notifications` |
| Appwrite Push | on | on | `appwritePush` |

- 35 route files use `isCloudProfile()`; 286 `useConsoleProfile()` /
  `getActiveProfileFeatures()` references exist in components; 38
  `features.* &&` guards.
- **UX-06 · Low · profile redirects are silent.** A self-hosted user who opens
  `/projects/:id/firewall` is redirected to the project overview with no
  explanation (`src/routes/_public/projects.$projectId.firewall.tsx:8-14`); the
  same pattern applies to marketplace, domain purchase and dedicated databases.
  Fix: show a one-time toast or an interstitial "Available on Appwrite Cloud"
  state, or hide the link and keep the redirect only for stale bookmarks.
- Most feature-gated surfaces are hidden from navigation rather than disabled.
  That is consistent with the convention for nav; create buttons use
  disable-with-tooltip in the main resource views.
- Language is not profile-gated: both profiles support `he`/`ja`, but the only
  picker is the debug menu (I18N-04).

### 5.7 Responsive and route behaviour

- Long lists use horizontal scrolling and URL-backed pagination; 30 fixed bulk
  bars are the main overflow risk (UX-05).
- No route-level `pendingComponent` means the previous page stays visible; that
  is the intended behaviour for list/tab routes.
- The project route's `beforeLoad` fails closed on 401/402/403/404 and surfaces
  the project error shell (`src/routes/_public/projects.$projectId.tsx:237-540`).
  This is good.

## 6. Top 20 issues

Severity is static risk, not a browser audit. Route/component names are the
primary screen affected.

| # | Severity | Area | Route/component | Evidence | Fix |
|---:|---|---|---|---|---|
| 1 | High | Contrast | All forms and error cards, dark theme | `--destructive` dark is 1.74:1; `FormMessage` uses `text-destructive` (`styles.css:251`, `form.tsx:132`, 337 usages) | Add a `--destructive-text` token mapped to `--destructive-foreground` in dark, use it for text/icons |
| 2 | High | Contrast | Sign-in, create flows, all `brandCta` buttons | White on `#fd366e` is 3.54:1; 114 call sites (`styles.css:686-687`, `button.tsx:16`) | Darken the CTA or use a dark foreground; validate both themes at 4.5:1 |
| 3 | High | Contrast / keyboard | All buttons and inputs | Ring 1.36:1 light / 2.33:1 dark; input border 1.23/1.28; `ring-ring/50` (`styles.css:141-143,709`, `button.tsx:8`) | 3:1 ring and border tokens; full-opacity 2px focus ring with offset |
| 4 | High | i18n | OAuth consent, analytics, account switcher, firewall | 400 keys missing both; 320 console-scope sites; `OAuth2ConsentCard.tsx:329`, `TrafficSplit.tsx:228` | Add dictionary entries; add a merged-dictionary coverage CI check |
| 5 | High | i18n | All he/ja pages | 210 he / 256 ja conflicting duplicate keys (`he/project-misc.ts:19` vs `he/databases.ts:776`; `ja/sites.ts:244` vs `ja/shared-ui.ts:93`) | One value per key; move shared keys; test merged output |
| 6 | High | A11y names | CopyableId (148 sites) and 160 icon-only controls | `CopyableId.tsx:93-100` has no copy label; `ServiceHeader.tsx:627` import/export has no name | `aria-label` or `sr-only` on every icon-only control; shared `IconButton` with required label |
| 7 | High | A11y forms | Create bucket/API key/webhook/user/project/table/DB | 17 manual-error dialogs with no `aria-invalid`/`role="alert"`; `CreateBucket.tsx:120-145` | Use `FormField`/`FormMessage`, `aria-invalid`, `aria-describedby`, focus first error |
| 8 | High | A11y tabs | All service pages (Auth, Storage, Functions, Sites, DBs) | 15 tablists / 21 tabs / 1 tabpanel; `ServiceHeader.tsx:322-380` | Route tabs as `nav` + links + `aria-current`; or full Radix Tabs pattern |
| 9 | High | A11y keyboard | Webhooks, domains, sites list rows | 36 clickable `TableRow`s, no keyboard path (`Webhooks.tsx:264-267`, `sites/View.tsx:803`) | Link-overlay or `role="link"` + `tabIndex=0` + Enter/Space + focus ring |
| 10 | High | A11y dialogs | CSV import, mobile sidebar, init panel, education/security curtains | 8 raw `role="dialog"`; 9 curtains; no trap/Escape/name (`CsvImportBox.tsx:174-190`, `FullScreenCurtain.tsx:38-59`) | Radix Dialog/Sheet; else `useFocusTrap`, Escape, `aria-labelledby`, restore trigger |
| 11 | Medium | A11y focus | All SPA navigation | No focus or route announcement after pathname change; `ConsoleLayout.tsx:241` has `tabIndex=-1` but no effect | Focus `main` or `h1` on route change; polite route announcer |
| 12 | Medium | Route UX | 89 project views | Full-area spinner on uncached query (`auth/users/View.tsx:344`, `functions/Overview.tsx:55`) | Keep previous data + `aria-busy`; skeleton in place; pass `initialData` |
| 13 | Medium | Route UX | Storage, org apps, project domains lists | Query error becomes first-run empty state (`storage/View.tsx:39,121`; `apps/View.tsx:34,77`; `domains/.../Domains.tsx:96,164`) | Render `QueryErrorState` with retry; only show empty when `!error` |
| 14 | Medium | RTL | Bulk bars, pagination, debug direction | 30 `start-1/2 -translate-x-1/2` bars; `Pagination.tsx:361` forces LTR; direction override overwritten (`page-direction.tsx:24-36`) | Logical centring + RTL test; `<bdi>` for numbers; honour pageDirection |
| 15 | Medium | Contrast | Status badges in light theme | Success 3.43:1, warning 2.95:1, error 4.24:1 at 12px (`badge.tsx:22-29`) | 700-level text tokens for light mode |
| 16 | Medium | Contrast | Secondary text across lists/settings | 224 opacity-modified muted text sites; `/60` is 2.32:1 light (`sites/View.tsx:907`, `SiteDeployments.tsx:808`) | 4.5:1 subtle-text token; opacity only for disabled |
| 17 | Medium | i18n | Browser tabs and marketing SSR | 269 English `pageTitle()` calls; `<html lang="en">`; no hreflang (`page-title.ts:32`, `__root.tsx:676`) | `translate()` titles; server locale for `lang`/`dir` |
| 18 | Medium | i18n UX | Language picker | Debug menu only; no browser detection (`DebugMenu.tsx:1351`, `active-language.ts:12`) | Account language setting; `navigator.languages`; cookie for SSR |
| 19 | Medium | i18n formatting | Migrations, analytics, blocks | `getEntityLabel()` appends English `s`; analytics units literal; block relative date English (`MigrationDetailsDrawer.tsx:33`, `format.ts:10`) | Singular/plural keys, localized units, date-fns locale |
| 20 | Medium | Process | CI | No axe/a11y job and no i18n coverage job (`.github/workflows/console.yml:79-101`; `package.json:55-56`) | Add `axe-core` Playwright checks and fail on missing/conflicting translations |

## 7. What the Rust Worker must provide

The UI can only be as good as the API contract it renders. This is the
Console-facing minimum; [`console-api-coverage.md`](console-api-coverage.md)
already lists which routes are served, missing or Cloud-only.

### 7.1 Errors the Console can render

The Worker's envelope is already the reference shape:

```json
{ "message": "…", "code": 404, "type": "document_not_found", "version": "2.7.2" }
```

`crates/fullboard/worker/src/http.rs:56` emits it, `http.rs:48` has the route
404, and `access.rs:209` maps denials. Requirements:

| Status / type | UI consumer | Required Worker behaviour |
|---|---|---|
| `400 general_argument_invalid` | `getErrorMessage()` in toasts and forms | Keep the reference ``Invalid `field` param: …`` shape; never return 200 with an error body |
| `401 user_unauthorized`, `user_more_factors_required`, `general_unauthorized_scope` | `RequireAuth.tsx:171`, `hooks/auth.ts:433` | Use 401, not 501, for a missing/expired session or scope; keep the type stable |
| `402 budget_limit`, `outstanding_invoice` | `isHttpPaymentRequiredError` (`error-formatting.ts:302`), budget curtain | If the Worker serves a billing profile, emit 402 with these types; the UI shows the plan/budget curtain and does not retry blindly |
| `403 user_blocked`, `general_access_forbidden`, `general_api_disabled`, `general_service_disabled` | Error component / access screens | Preserve 403 and type; do not collapse into 404 |
| `404 project_not_found`, `<resource>_not_found`, `general_route_not_found` | `formatResourceNotFoundError` (`error-formatting.ts:281`), project error shell | Stable `*_not_found` types and a user-safe message; route misses use `general_route_not_found` |
| `408 database_timeout` | `isHttpRequestTimeoutError` (`error-formatting.ts:175`) | Emit the type the UI keys on; the UI offers a query/index hint |
| `409 general_resource_locked` | `getVcsInstallationErrorKind` (`error-formatting.ts:128`) | Keep the lock type so the Git reconnect UI does not offer a destructive retry |
| `412 user_password_reset_required` | Auth redirects | Preserve 412; do not turn it into 401 |
| `429 general_rate_limit_exceeded` | Toast / form error | Include `Retry-After` and keep the type; the UI shows the message, not a silent empty list |
| `500 Server Error` / `general_unknown` | Error component | Mask internal details; the UI already renders a generic message and reports the request |
| `501 general_feature_unsupported`, `general_query_unsupported` | Inline error / toast | Use 501 only for a genuinely unimplemented capability, with a safe message; never return 501 for a valid session/key (`error-consistency.md` F-01/F-02) |
| `503 general_service_unavailable` | Error component | Stable type and safe message; no HTML or Cloudflare 1101 page |

Additional error requirements:

- Never return HTML, a raw Cloudflare error page, an empty body, or a `200` with
  `{ "error": ... }`; the Console parses JSON.
- Keep `type` as a stable machine contract. The UI branches on
  `project_not_found`, `*_not_found`, `outstanding_invoice`, `budget_limit`,
  `general_resource_locked`, `provider_repository_not_found`,
  `database_timeout`, `user_more_factors_required` and
  `general_unauthorized_scope`.
- Keep `message` short, user-safe and free of SQL, stack traces, file paths,
  tokens or internal host names. The Console displays it directly (dynamic API
  messages are not translated by policy, `AGENTS.md:1479`).
- For `429`, include `Retry-After` and the `X-RateLimit-*` headers; the UI can
  render the message and a retry delay.
- For `401`, clear the session only when the type says the session is invalid.
  A `501` or `403` must not log the user out.

### 7.2 Pagination

The Console sends `Query.limit`, `Query.offset`, `Query.orderAsc/Desc`,
`Query.select`, filters and `total` through the SDK. Requirements:

- Honour `limit` exactly (the UI uses 10, 12 and 25 by default; constants are in
  `src/lib/react-query/hooks/constants.ts:21-30`). Do not silently cap a page to
  a smaller size.
- Return `total` when `total` is true (default), and omit or consistently zero it
  when `total=false` (`crates/fullboard/worker/src/records.rs:452-485`). Do not
  return a `total` that ignores the filter/search.
- Keep the existing 5,000 count cap; the UI treats `total >= 5000` as a lower
  bound (`src/lib/list-total.ts:7-11`), so do not return an exact-looking total
  above the cap.
- Return `[]`, never `null`, for an empty page. Keep the response key
  (`buckets`, `users`, `documents`, ...) stable.
- Make ordering deterministic for `$createdAt`, `$updatedAt`, `$id` and sort
  fields so pages do not duplicate or skip rows. The UI has no client-side
  dedupe for most lists.
- Support cursor pagination where the Console uses it (`Query.cursorAfter` /
  `cursorBefore`); return `404 general_cursor_not_found` for an expired cursor,
  as the catalog already does (`catalog_page.rs:117-122`).
- Keep `total` out of cursor responses when it was not requested; a cursor list
  should not require a full count.

### 7.3 Locale data

- Honour `X-Appwrite-Locale` on every request, not only `/v1/locale`
  (`crates/fullboard/worker/src/locale.rs:85`, `:146`, `:162`). The Console's SDK
  sends `en`, `he` or `ja` from `setLocale`
  (`src/lib/appwrite/sdk.ts:304-314`); CORS already allows the header
  (`cors.rs:11`).
- Support the `locale` query parameter as an override, matching the reference
  precedence (`query` last, then header, then `APP_LOCALE`).
- Return localized `countries` and `continents` names for `he` and `ja`, plus
  `locale.country.unknown` for an unknown country
  (`crates/fullboard/worker/src/locale.rs:172-220`; data in
  `app/config/locale/translations/{he,ja}.json`).
- Return the supported language catalogue with `name`, `code` and `nativeName`;
  the Console uses it for the locale picker.
- Keep currency and language names in their reference form unless the PHP
  reference starts translating them; the UI can display English names for those
  product data fields.
- Localize transactional emails used by auth flows from the same `emails.*`
  keys (`build.rs:54-70`).
- Do not claim localized API error messages unless they are actually localized.
  `src/lib/utils/error-formatting.ts:291` currently assumes they are; either
  localize them or keep the comment honest and return stable English messages.

### 7.4 Response and transport requirements

- `Content-Type: application/json; charset=UTF-8` for every API response, with
  the reference cache headers on errors (`http.rs:56-70`).
- CORS must include `X-Appwrite-Locale`, `X-Appwrite-Project`,
  `X-Appwrite-Key`, `X-Appwrite-JWT` and `X-Appwrite-Mode` on preflight.
- List responses must keep the resource key and `total`; detail responses must
  keep `$id`, `$createdAt` and `$updatedAt` so React Query keys, pagination and
  `DateTooltip` work.
- Return a stable `version` string; the UI and support workflows show it in
  error metadata.
- For unsupported query methods, return `501 general_query_unsupported` with a
  safe message rather than a 500 or a silently different result; the UI can
  render the message and the user can adjust filters.
- See [`error-consistency.md`](error-consistency.md) for the remaining status
  and message drift between the PHP reference and the Worker, and
  [`console-api-coverage.md`](console-api-coverage.md) for the routes that are
  still missing or Cloud-only.

## 8. Re-check

Run from the repository root. Bun is required to build or serve the Console; it
is absent in this environment, so these are static checks only.

```sh
# Route and state inventory
find apps/console/src/routes -type f | wc -l
grep -rl "loader:" apps/console/src/routes --include='*.tsx' | wc -l
grep -rl "errorComponent" apps/console/src/routes --include='*.tsx' | wc -l
grep -rl "notFoundComponent" apps/console/src/routes --include='*.tsx' | wc -l
grep -rn "pendingComponent" apps/console/src/routes --include='*.tsx'

# i18n inventory
find apps/console/src/lib/i18n/dictionaries -name '*.ts' | sort
grep -rhoE "t\('[^']+'" apps/console/src --include='*.ts' --include='*.tsx' | wc -l
grep -rn "pageTitle(" apps/console/src/routes --include='*.tsx' | wc -l

# Accessibility surfaces
grep -rn 'role="dialog"' apps/console/src --include='*.tsx'
grep -rn '<DialogContent' apps/console/src --include='*.tsx' | wc -l
grep -rn 'aria-invalid' apps/console/src/components/pages --include='*.tsx' | wc -l
grep -rn 'aria-describedby' apps/console/src/components/pages --include='*.tsx' | wc -l

# Contrast tokens
grep -n -- "--background:\|--foreground:\|--muted-foreground:\|--destructive:\|--border:\|--input:\|--ring:\|--brand-cta:" apps/console/src/styles.css

# Worker contract
sed -n '48,75p' crates/fullboard/worker/src/http.rs
sed -n '80,100p' crates/fullboard/worker/src/locale.rs
sed -n '60,80p' crates/fullboard/worker/src/catalog_page.rs
```

The i18n quality scripts are `bun run i18n:audit:he` and
`bun run i18n:audit:ja` (`apps/console/package.json:55-56`). They were not run
because Bun is absent.