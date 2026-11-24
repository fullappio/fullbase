# Console i18n fixes: duplicate keys and missing-key fallbacks

Change record for the duplicate-translation and missing-key findings in
[`console-ui-quality.md`](console-ui-quality.md) (I18N-01, I18N-02). The work is
limited to `apps/console/src/lib/i18n/**`, one static check script, and this
document. No Rust crate, configuration, RFC or other document was changed, and
nothing was committed.

- **Snapshot:** 2026-11-24, worktree `apps/console` already carried about 250
  modified files from other processes. The dictionary files had no uncommitted
  changes and no commit between the audit snapshot and `HEAD` touched them
  (`git diff 6b13f2fa13 HEAD -- apps/console/src/lib/i18n` was empty before this
  change).
- **Not run:** Bun is not installed and `apps/console/node_modules` is absent, so
  there was no `bun install`, `bun run check` (tsc), ESLint, Prettier, unit test
  or browser run. Validation used Node 24.22.2 (native TypeScript type
  stripping) and Python 3.12 for the exhaustive dictionary parse.
- **No new translations:** every surviving Hebrew and Japanese value already
  existed in one of the dictionary files. Conflicts were resolved by choosing
  among the competing values, never by writing a new string.

## 1. Counts before and after

Measured by parsing every entry of the 17 domain files per language, not by
sampling. "Duplicate key" means one English key defined more than once in the
merged key space; "conflicting" means the definitions had different values.

| Metric | `he` before | `he` after | `ja` before | `ja` after |
|---|---:|---:|---:|---:|
| Dictionary entries | 16,969 | 15,491 | 16,976 | 15,499 |
| Unique merged keys | 15,333 | 15,491¹ | 15,341 | 15,499¹ |
| Duplicate keys (any occurrence) | 1,021 | 0 | 1,019 | 0 |
| Extra duplicate entries (additional copies) | 1,636 | 0 | 1,635 | 0 |
| Conflicting keys (different values) | 213 | 0 | 256 | 0 |
| Duplicate keys within one file | 41 | 0 | 41 | 0 |
| Duplicate keys across files | 993 | 0 | 992 | 0 |
| Conflicting keys across files | 207 | 0 | 252 | 0 |
| `t()` keys absent, audit baseline (8,857 literals) | 400 | 242² | 401 | 243² |
| `t()` keys absent, current source (8,881 literals) | 424 | 266² | 425 | 267² |

¹ 15,333 / 15,341 translated keys plus 158 explicit English fallbacks.
² 158 fallbacks added per language; the remaining keys stay on the existing
runtime fallback (see [section 5](#5-missing-keys)).

**Why the audit says 991 / 992 duplicates and 210 / 256 conflicts.** The audit
does not document its extractor. This pass parses every entry, so it also finds
the 41 within-file repeats per language. The Japanese conflict count matches
exactly (256); cross-file Hebrew conflicts are 207 here versus 210 in the audit,
and three of those are conflicts inside a single file. Either way the result is
zero after the fix.

## 2. What was wrong

- `dictionaries/<lang>/index.ts` spread 17 domain objects into one map. A key
  defined twice silently rendered whichever file was spread last; the losing
  translation was dead code.
- `shared-ui.ts`, `project-misc.ts`, `functions.ts`, `account-global.ts` and
  `organizations.ts` had accumulated copies of generic keys (`Cancel`, `Copy ID`,
  `Loading rows…`, `Delete`, ...) that also existed in later domain files.
- Some files repeated a key internally (`project-misc.ts` 19 times,
  `databases.ts` 22 times in Hebrew; plus one in `ja/product-pages.ts`), which a
  TypeScript object literal collapses to the last value.
- One non-duplicate defect surfaced while checking: `he/auth-storage.ts` had
  `prompt: ''`, an intentional empty fragment used when a sentence is assembled
  around an OAuth provider name. It was left as is; the check script does not
  flag empty values for that reason.

## 3. How conflicts were resolved

Deterministic precedence, implemented once and reproducible:

1. **Identical values:** keep one entry, delete the rest. No rendering change.
2. **Different values:** score the competing values by the number of files that
   use them (majority); on a tie, keep the value that wins today (last spread in
   `index.ts`), so no screen changes by accident.
3. **Glossary guard:** candidates that violate the language rules in
   `apps/console/AGENTS.md` and `scripts/i18n-audit-<lang>.ts` are discarded
   first when a compliant candidate exists (Hebrew `Session` = `סשן`, `Firewall`
   and `Endpoint` stay Latin, Japanese duration units take no space, ...).
4. **Explicit override:** 39 keys where the majority was contextually wrong.
   The value is always copied from an existing entry.
5. **Placement:** the surviving entry stays in the highest-priority file that
   already held the winning value: `shared-ui.ts`, then `project-misc.ts`, then
   `account-global.ts`, `organizations.ts`, `auth-storage.ts`, `functions.ts`,
   `sites.ts`, `databases.ts`, `videos.ts`, `reviews.ts`, then the marketing
   files. Generic keys therefore consolidate in `shared-ui.ts` (1,111 `he` /
   1,110 `ja` entries kept) instead of drifting into `databases.ts`.

All 469 conflicting keys (213 `he` + 256 `ja`) now have exactly one entry.
**395 of them already rendered the chosen value**, so only 74 renderings change:
27 `he` and 47 `ja`, listed in Appendix B. The other 3,271 extra entries were
duplicates with an identical value or a losing value that no screen rendered.

### Explicit overrides (39)

Every value below already existed in at least one dictionary file.

| Language | Key | Kept value | Reason |
|---|---|---|---|
| `he` | `Firewall` | Firewall | Sub-brand kept in Latin by the Hebrew glossary |
| `he` | `Endpoint` | Endpoint | Technical term kept in Latin |
| `he` | `Session` | סשן | Glossary: never the Latin word |
| `he` | `Time of day` | שעה ביום | Time of day, not duration of day |
| `he` | `Idle in transaction` | לא פעיל בטרנזקציה (Idle in transaction) | Postgres state, not "idle scan" |
| `he` | `Primary` | ראשי | Hebrew UI label for the primary index/column |
| `he` | `Download` | הורדה | Buttons use the nominal form |
| `he` | `Commits` | קומיטים | Git term used by Hebrew developers |
| `he` | `Page` | עמוד | Pagination page, not a sheet of paper |
| `he` | `State` | מדינה/מחוז | Address field, broader than a US county |
| `he` | `Select a state` | בחרו מדינה/מחוז | Same field |
| `he` | `Please select a state` | בחרו מדינה/מחוז | Same field |
| `he` | `equal` | שווה ל- | Filter operator glossary |
| `he` | `not equal` | שונה מ- | Filter operator glossary |
| `he` | `greater than or equal` | גדול או שווה ל- | Filter operator glossary |
| `he` | `less than or equal` | קטן או שווה ל- | Filter operator glossary |
| `he` | `is null` | ריק | Filter operator glossary |
| `he` | `is not null` | אינו ריק | Filter operator glossary |
| `he` | `Sample` | דוגמה | Analytics sampling, not a dummy value |
| `he` | `created successfully` | נוצר בהצלחה | Toast after a singular resource name |
| `ja` | `Endpoint` | Endpoint | Technical term kept in Latin |
| `ja` | `Function runtimes` | Function のランタイム | `Functions` stays as the product name |
| `ja` | `Gravity` | 基準位置 | Image crop gravity, not physics |
| `ja` | `Time of day` | 時刻 | Schedule column type |
| `ja` | `Quality` | 画質 | Video/image quality |
| `ja` | `Identities` | ID 連携 | Account identities are linked IDs |
| `ja` | `Verification` | 検証 | Domain verification |
| `ja` | `Suggested` | 推奨 | "Recommended" badge, not "already proposed" |
| `ja` | `Select an image` | イメージを選択 | Japanese UI wording |
| `ja` | `Are you sure you want to remove` | 次を削除してもよろしいですか | Matches the "Are you sure ..." prompt shape |
| `ja` | `1 Week` | 1週間 | Japanese units take no space |
| `ja` | `1 Month` | 1か月 | Same |
| `ja` | `3 Months` | 3か月 | Same |
| `ja` | `6 Months` | 6か月 | Same |
| `ja` | `1 Year` | 1年 | Same |
| `ja` | `2 Years` | 2年 | Same |
| `ja` | `5 Years` | 5年 | Same |
| `ja` | `10 Years` | 10年 | Same |
| `ja` | `Welcome to Acme` | Acmeへようこそ | Particle follows the proper noun without a space |

The other 430 conflicts were decided by the majority/glossary rules; 35 of them
change what renders and are listed with the rest in
Appendix B. Noteworthy outcomes include the
audit examples:

- `Name is required` → `שם הוא שדה חובה` (3 files) instead of `נדרש שם`.
- `Are you sure you want to delete` → the form with the trailing `את` (5 files).
- `Copy ID` (`ja`) → `ID をコピー` (7 files) instead of `ID のコピー`.
- `Blocked`, `Expires`, `Created`, `Duration`, `Learn more` and the search
  placeholders keep the value most files already used.

## 4. Regression guard

### Merge helper

`src/lib/i18n/dictionaries/merge.ts` now performs the spread. It keeps the
existing last-wins behaviour in production but:

- **throws in development** when two files define the same key with different
  values (the dictionary chunk then fails to load, loudly);
- logs one `console.warn` per conflicting key in production;
- writes the same merged map as before.

### Static check

`apps/console/scripts/i18n-check-dictionaries.ts` parses the 18 files per
language (17 domain files plus `fallbacks.ts`) and fails on:

- a key defined twice within one file;
- the same key with different values in two files.

Same-value duplicates across files are warnings; `--strict` fails on them too.
Both languages are clean today, so `--strict` is the recommended gate.

```bash
cd apps/console

# Bun (the repo's runtime and the CI path)
bun run scripts/i18n-check-dictionaries.ts --strict

# Node 24 fallback when Bun is unavailable
node scripts/i18n-check-dictionaries.ts --strict
```

Expected output:

```text
he: 18 files, 15491 entries, 0 duplicate keys, 0 conflicting
ja: 18 files, 15499 entries, 0 duplicate keys, 0 conflicting

i18n dictionary check passed (0 warning(s), strict).
```

`package.json` was not modified, so the script has no `i18n:check` alias yet.
Add `"i18n:check": "bun run scripts/i18n-check-dictionaries.ts --strict"` when
wiring CI; the script exits `1` on any error, so it can be a workflow step as is.

## 5. Missing keys

**Fallbacks added: 158 per language.** `dictionaries/<lang>/fallbacks.ts` lists
the top missing surfaces from the audit (OAuth2 consent and its sibling cards,
analytics traffic split and export, change-plan wizard, site analytics card,
review credits, firewall conditions, account switcher, account applications, Git
silent mode). Each entry is the English source as its own value:

```ts
'Allow all': 'Allow all',
```

This does not change rendering: `translateText()` already returns the key when a
translation is missing. The entries make the gap explicit, keep the merged key
set stable and give translators a single place to replace. The file is spread
**first** in `index.ts`, so a real translation in any domain file wins.

**Intentionally left missing: 266 `he` / 267 `ja`.** These are the audit's
remaining surfaces (analytics details, database engines, alternative-to
comparison pages, passkeys, billing alerts, CSV import/export, sales wizard,
Magic URL, ...). They stay on the runtime English fallback because translating
them would mean inventing Hebrew or Japanese copy outside this task. The full
list, grouped by source file, is in
Appendix D.

**Measurement drift.** Other processes kept editing Console components during
this task. The initial scan for this task saw 8,857 distinct `t()` literals (the
audit reports 8,870); a final rescan sees 8,881. The end-state gap on the current
source is therefore 266 / 267, versus 242 / 243 on the key set this task started
from. Both numbers are in [section 1](#1-counts-before-and-after).

## 6. Verification performed

```bash
# duplicate / conflict gate (Node 24)
cd apps/console && node scripts/i18n-check-dictionaries.ts --strict

# every dictionary module is valid TypeScript and exports one string map
node --input-type=module -e "…import each dictionaries/{he,ja}/*.ts…"

# merged map through the real merge helper
# (temp copies of index.ts with explicit .ts specifiers, then import)
```

Results:

- 18 files per language parse; 15,491 `he` / 15,499 `ja` entries; 0 duplicate
  and 0 conflicting keys.
- All 34 domain dictionary modules import under Node's type stripping and export
  one `Record<string, string>`.
- The merged map keeps every pre-existing unique key (15,333 `he` / 15,341 `ja`)
  and adds exactly the 158 fallbacks per language. Compared with the pre-fix
  merged map, only the 27 `he` / 47 `ja` values in Appendix B differ.

Not verified because the toolchain is absent: `tsc --noEmit`, ESLint, Prettier,
`bun test`, and a browser run. The new files follow the existing formatting
(single quotes, no semicolons, 2-space indent, long properties wrapped after
the colon), but run `bun run format` and `bun run check` before merging.

## 7. Files changed

| File | Change |
|---|---|
| `apps/console/src/lib/i18n/dictionaries/he/*.ts` (17 domain files) | 1,636 duplicate entries removed, 27 values changed |
| `apps/console/src/lib/i18n/dictionaries/ja/*.ts` (17 domain files) | 1,635 duplicate entries removed, 47 values changed |
| `apps/console/src/lib/i18n/dictionaries/{he,ja}/index.ts` | merge through `mergeDictionaries`, fallbacks spread first |
| `apps/console/src/lib/i18n/dictionaries/{he,ja}/fallbacks.ts` | new, 158 English fallbacks each |
| `apps/console/src/lib/i18n/dictionaries/merge.ts` | new merge helper with duplicate guard |
| `apps/console/scripts/i18n-check-dictionaries.ts` | new static duplicate/conflict check |
| `docs/console-i18n-fixes.md` | this document |

<details>
<summary><strong>Appendix A: duplicate counts per file</strong></summary>

Entries before → after. The difference is duplicate entries removed; a file can
also lose entries to a higher-priority file and gain none.

| File | `he` before | `he` after | `ja` before | `ja` after |
|---|---:|---:|---:|---:|
| `campaigns.ts` | 129 | 129 | 129 | 129 |
| `enterprise.ts` | 39 | 38 | 39 | 38 |
| `solutions.ts` | 186 | 180 | 186 | 181 |
| `alternatives.ts` | 1,446 | 1,438 | 1,436 | 1,427 |
| `marketing.ts` | 1,489 | 1,258 | 1,493 | 1,263 |
| `product-pages.ts` | 913 | 888 | 915 | 889 |
| `pricing.ts` | 242 | 231 | 242 | 230 |
| `shared-ui.ts` | 1,153 | 1,111 | 1,153 | 1,110 |
| `account-global.ts` | 1,161 | 1,044 | 1,161 | 1,054 |
| `organizations.ts` | 1,319 | 1,138 | 1,319 | 1,128 |
| `project-misc.ts` | 3,251 | 3,098 | 3,267 | 3,123 |
| `auth-storage.ts` | 1,414 | 1,201 | 1,414 | 1,201 |
| `functions.ts` | 632 | 464 | 632 | 437 |
| `sites.ts` | 499 | 276 | 499 | 304 |
| `databases.ts` | 1,979 | 1,732 | 1,974 | 1,721 |
| `videos.ts` | 902 | 894 | 902 | 892 |
| `reviews.ts` | 215 | 213 | 215 | 214 |
| `fallbacks.ts` | - | 158 | - | 158 |
| **Total** | **16,969** | **15,491** | **16,976** | **15,499** |

</details>

<details>
<summary><strong>Appendix B: renderings that change (74)</strong></summary>

Only these keys render different text after the fix. Every other conflict kept
the value that was already displayed.

### `he`

| Key | Kept value | Dropped values | Why |
|---|---|---|---|
| `Commits` | קומיטים | Commits | explicit override |
| `Download` | הורדה | הורידו | explicit override |
| `Firewall` | Firewall | חומת אש | explicit override |
| `Presets` | Presets | תבניות מוכנות | majority vote |
| `Redirect` | הפניה | הפניה מחדש | majority vote |
| `Redo` | ביצוע מחדש | ביצוע חוזר | majority vote |
| `Prompt` | פרומפט | הנחיה | majority vote |
| `Endpoint` | Endpoint | נקודת קצה | explicit override |
| `Page` | עמוד | דף | explicit override |
| `Search...` | חיפוש… | חיפוש... | majority vote |
| `Select` | בחירה | בחרו | majority vote |
| `Scheduled` | מתוזמן | מתוזמנת | majority vote |
| `equal` | שווה ל- | שווה | explicit override |
| `not equal` | שונה מ- | לא שווה | explicit override |
| `greater than or equal` | גדול או שווה ל- | גדול או שווה | explicit override |
| `less than or equal` | קטן או שווה ל- | קטן או שווה | explicit override |
| `is null` | ריק | ריק (null) | explicit override |
| `is not null` | אינו ריק | לא ריק (null) | explicit override |
| `View all` | הצגת הכול | צפייה בכל | majority vote |
| `Primary` | ראשי | Primary | explicit override |
| `has been created` | נוצר | נוצר בהצלחה | majority vote |
| `has been deleted` | נמחק | נמחקה בהצלחה | majority vote |
| `Sample` | דוגמה | דמה | explicit override |
| `created successfully` | נוצר בהצלחה | נוצרו בהצלחה | explicit override |
| `Time of day` | שעה ביום | משך ביום | explicit override |
| `Idle in transaction` | לא פעיל בטרנזקציה (Idle in transaction) | סרק בטרנזקציה | explicit override |
| `Session` | סשן | Session | explicit override |

### `ja`

| Key | Kept value | Dropped values | Why |
|---|---|---|---|
| `Function runtimes` | Function のランタイム | 関数のランタイム | explicit override |
| `Background` | 背景 | バックグラウンド | majority vote |
| `Contact sales` | 営業に連絡 | 営業に問い合わせ / 営業にお問い合わせ | majority vote |
| `Copied` | コピー済み | コピーしました | majority vote |
| `Created` | 作成日 | 作成日時 | majority vote |
| `Duration` | 所要時間 | 期間 | majority vote |
| `Expires` | 期限 | 有効期限 | majority vote |
| `Gravity` | 基準位置 | 重力 | explicit override |
| `Phone` | 電話 | 電話番号 | majority vote |
| `Welcome to Acme` | Acmeへようこそ | Acme へようこそ | explicit override |
| `Endpoint` | Endpoint | エンドポイント | explicit override |
| `Quality` | 画質 | 品質 | explicit override |
| `Activate deployment` | デプロイを有効化 | デプロイの有効化 | majority vote |
| `Add account` | アカウントを追加 | アカウントの追加 | majority vote |
| `Cancel build` | ビルドをキャンセル | ビルドのキャンセル | majority vote |
| `Delete deployment` | デプロイを削除 | デプロイの削除 | majority vote |
| `Redeploy deployment` | デプロイを再実行 | デプロイの再実行 | majority vote |
| `Search...` | 検索… | 検索... | majority vote |
| `Select organization` | 組織を選択 | Organization を選択 | majority vote |
| `No executions yet` | 実行はまだありません | 実行がまだありません | majority vote |
| `Select branch` | ブランチを選択 | Branch を選択 | majority vote |
| `Clone template` | テンプレートをクローン | テンプレートのクローン | majority vote |
| `1 Week` | 1週間 | 1 週間 | explicit override |
| `1 Month` | 1か月 | 1 か月 | explicit override |
| `3 Months` | 3か月 | 3 か月 | explicit override |
| `6 Months` | 6か月 | 6 か月 | explicit override |
| `1 Year` | 1年 | 1 年 | explicit override |
| `2 Years` | 2年 | 2 年 | explicit override |
| `5 Years` | 5年 | 5 年 | explicit override |
| `10 Years` | 10年 | 10 年 | explicit override |
| `of` | / | の | majority vote |
| `items` | 項目 | 件 | majority vote |
| `Leave blank to auto-generate` | 空白のままにすると自動生成されます | 空欄で自動生成 / 空欄の場合は自動生成 | majority vote |
| `General` | 全般 | 一般 | majority vote |
| `Location` | ロケーション | 場所 | majority vote |
| `Add domain` | ドメインを追加 | ドメインの追加 | majority vote |
| `Are you sure you want to remove` | 次を削除してもよろしいですか | 本当に削除しますか | explicit override |
| `No domains yet` | ドメインはまだありません | ドメインがまだありません | majority vote |
| `selected` | 選択済み | 選択 | majority vote |
| `used` | 使用済み | 使用中 | majority vote |
| `Production branch` | 本番ブランチ | 本番 Branch | majority vote |
| `Verification` | 検証 | 確認 | explicit override |
| `Updated` | 更新日 | 更新日時 | majority vote |
| `Suggested` | 推奨 | 提案済み | explicit override |
| `Created:` | 作成: | 作成日: | majority vote |
| `Select an image` | イメージを選択 | Image を選択 | explicit override |
| `Time of day` | 時刻 | 時間帯 | explicit override |


</details>

<details>
<summary><strong>Appendix C: keys added as English fallbacks (158 per language)</strong></summary>

#### `components/global/auth/OAuth2ConsentCard.tsx` (33 keys, he, ja)

- After authorizing, return to your device
- Allow access to
- Allow all
- Basic identity
- Choose which organizations
- Choose which projects
- Copy scope
- Custom access
- Customize access
- Full access
- Limit every selected permission to viewing data - nothing can be created, changed, or deleted.
- Organization access
- Pick at least one organization, or
- Pick at least one project, or
- Read + Write
- Select at least one permission.
- You can limit
- You can revoke access anytime
- You'll be returned to
- Your selection was too long to grant scope-by-scope, so a fully selected tier was granted as full tier access instead.
- access the projects you choose
- can access.
- can recognize your account.
- fully manage your Appwrite account
- gets no organization access.
- gets no project access.
- is always shared so
- is requesting access to your Appwrite account.
- manage the organizations you choose
- only gets the permissions you selected below.
- to specific projects and actions.
- view your identity
- will be able to manage your organizations, projects, and their data on your behalf.

#### `components/pages/projects/$projectId/analytics/_components/TrafficSplit.tsx` (18 keys, he, ja)

- By type
- Click to filter
- Click to remove filter
- Copy count
- Copy share
- Exclude bots
- Exclude humans
- Filter by this bot
- Filter by this category
- Humans vs bots
- Measure
- No named agents in this range
- No traffic in this range
- Other bots
- People versus automated traffic, split by bot type
- Show bots only
- Show humans only
- pts

#### `components/pages/organizations/$orgId/billing/ChangePlanWizardFullscreen.tsx` (14 keys, he, ja)

- Add a payment method.
- Enter an organization name.
- Finish adding your payment method.
- Finish adjusting your organization for the target plan.
- Resolve the issues listed above to continue.
- Select a different plan to continue.
- Select a plan to continue.
- Tell us why you are downgrading.
- The selected plan does not support the
- This organization is managed by Appwrite. Contact support to change plans.
- This plan change is blocked
- You already have a free organization.
- addon. Remove it before changing plans.
- could not be checked against the new plan limits.

#### `components/pages/projects/$projectId/reviews/_components/Credits.tsx` (14 keys, he, ja)

- A normal review costs 50 credits. Answers to comments are free.
- All included credits are used. New pull requests are not reviewed until the next billing cycle or an upgrade.
- All included credits are used. New pull requests are not reviewed until the next billing cycle, or until you turn on extra credits.
- Buy extra credits
- Extra credits past the allowance are billed with your usage, up to your budget cap.
- Extra review credits turned off
- Extra review credits turned on
- Failed to update extra review credits
- Manage budget
- Review credits this cycle
- Review credits this cycle (this project)
- Reviews stop when the included credits are used, so you are never billed for extra credits.
- Upgrade for more credits
- {extra} extra credits so far, about ${cost} on your next invoice.

#### `components/pages/projects/$projectId/sites/_components/SiteAnalyticsCard.tsx` (12 keys, he, ja)

- Add a domain to this site first.
- Add analytics
- Creates a property for this domain, then shows a one-line install.
- Install tracking and load a page on the site.
- None yet
- Not tracking this site yet
- See who visits {site}
- This site has no domain yet.
- Top sources
- View analytics
- View analytics for this source
- Waiting for the first visitor

#### `components/pages/projects/$projectId/analytics/_components/ExportMenu.tsx` (11 keys, he, ja)

- CSV data
- Data export downloaded
- Key metrics, trends and top breakdowns
- PDF report
- Preparing data export...
- Preparing report...
- Report downloaded
- Summary, time series and all breakdowns (.tar.gz)
- Uses the current date range, filters and comparison
- Your browser does not support creating compressed archives.
- breakdowns were not included. See the README for details.

#### `components/pages/projects/$projectId/firewall/_components/ConditionsBuilder.tsx` (11 keys, he, ja)

- Empty for guests and API keys. Add an "Is empty" condition in a separate rule to block them too.
- Read from the user JWT (x-appwrite-user-jwt) on the request. Empty when the request has none.
- Select a continent
- Sites requests have no user session. Remove this condition or pick another.
- e.g. California
- e.g. Chrome
- e.g. EU
- e.g. London
- e.g. US
- e.g. Windows
- e.g. api.example.com

#### `components/pages/projects/$projectId/functions/GitSilentModeCard.tsx` (11 keys, he, ja)

- Build every push that matches your branch and path rules. When off, deploy from Create deployment.
- Choose what happens when you push to the connected repository.
- Deploy on push
- Git automation
- Needs deploy on push. Manual deployments choose whether to go live.
- Needs deploy on push. Manual deployments have no pull request.
- One summary per pull request with the build status and preview link, kept up to date.
- Post build summaries
- Pushes to this branch go live. Other branches get preview deployments.
- Report commit status
- Show building, passed or failed on each commit. Can be required in branch protection.

#### `components/global/shared/ConsoleAccountSwitcherDialog.tsx` (9 keys, he, ja)

- Add another account
- Could not add an account.
- Could not load your accounts.
- Could not sign out of all accounts.
- Could not switch account.
- No accounts are signed in on this browser yet.
- Sign out of all accounts
- Stay signed in to several Console accounts on this browser and switch the active one. Signing in another account adds it here instead of replacing this one.
- Switch

#### `components/pages/account/Applications.tsx` (9 keys, he, ja)

- Are you sure you want to revoke access for this application? All of its active tokens will stop working, and you may need to authorize it again to use it.
- Client URL
- Failed to revoke token
- Hide authorization details
- Loading tokens
- No active tokens for this authorization.
- Show authorization details
- Token has been revoked
- authorizations and their active tokens. You may need to authorize it again to use it.

#### `components/global/auth/OAuth2OutcomeCard.tsx` (6 keys, he, ja)

- No access was granted to
- Return to
- application
- to continue. If it didn’t open automatically, use the button below.
- to continue. You can close this tab.
- was not given access to your account

#### `components/global/auth/OAuth2RelayCard.tsx` (5 keys, he, ja)

- If you are not redirected, please click on the following
- OAuth docs
- Your OAuth login flow is missing a proper redirect URL. Please check the
- and send request for new session with a valid callback URL.
- link

#### `components/global/auth/OAuth2ResourceSelector.tsx` (4 keys, he, ja)

- No matching
- Specific
- Type to search
- by name

#### `components/pages/products/features/analytics/AnalyticsPlatformVisual.tsx` (1 keys, he, ja)

- Top agents


</details>

<details>
<summary><strong>Appendix D: keys left missing (266 `he` / 267 `ja`)</strong></summary>

Keys are grouped by the first source file that uses them; the `he` / `ja`
prefix shows which languages still lack a translation.

#### `components/pages/projects/$projectId/auth/users/Security.tsx` (he 24, ja 24)

- he ja: Anyone with a code can pass this user second factor check.
- he ja: Back to user
- he ja: Enable MFA for this user before generating recovery codes.
- he ja: Enable MFA from the user overview before generating recovery codes.
- he ja: Every recovery code issued for this user stops working immediately. Share the new codes with the user after they are generated.
- he ja: Failed to generate recovery codes
- he ja: Failed to load recovery codes
- he ja: Generate recovery codes
- he ja: Loading recovery codes...
- he ja: MFA is disabled for this user
- he ja: MFA recovery codes
- he ja: Manage the passkeys and MFA recovery codes issued for this user.
- he ja: No recovery codes have been generated for this user yet.
- he ja: Passkeys are created by the user from your app sign-in flow. Administrators can rename or revoke them here.
- he ja: Passkeys are registered by the user on their device, not by an administrator.
- he ja: Recovery codes are ready. Regenerating invalidates every existing code.
- he ja: Recovery codes generated
- he ja: Recovery codes let this user sign in when their second factor is unavailable. Each code works once.
- he ja: Recovery codes regenerated
- he ja: Save these recovery codes now.
- he ja: Share these codes with the user through a secure channel. Each code can only be used once.
- he ja: The user will no longer be able to sign in with this passkey. This action cannot be undone.
- he ja: This user has not registered a passkey. They can add one from your app sign-in flow.
- he ja: View codes

#### `components/pages/alternative-to/$competitor/_components/PlausibleComparison.tsx` (he 14, ja 14)

- he ja: 10K pageviews a month
- he ja: 50K events a month
- he ja: Appwrite Analytics counts visitors the way Plausible does: no cookies, no stored IP addresses, identifiers that expire daily. Then it adds a free plan, bots and AI agents in plain view, and analytics that live next to your hosting, backend, and Firewall.
- he ja: Bots and AI crawlers removed. No report of what they read.
- he ja: Custom properties included
- he ja: Custom properties on Business
- he ja: One property, no trial clock
- he ja: One site, after a 30-day trial
- he ja: Plausible Starter
- he ja: Plausible counts pageviews and Appwrite counts events, which include pageviews and custom events. Appwrite Pro includes 100K events and five properties, then $3 per additional 100K events.
- he ja: Plus 1,030 bot visits, labeled
- he ja: Same privacy model
- he ja: Where they differ
- he ja: Your visitor count stays human either way. Appwrite just shows you the rest.

#### `components/pages/projects/$projectId/auth/EnablePasskeys.tsx` (he 8, ja 8)

- he ja: Add your app as a web platform to suggest its domain.
- he ja: Another domain
- he ja: Enable passkeys
- he ja: No web platform on this domain yet. Add your app as a web platform so users can sign in.
- he ja: Passkeys are bound to the domain of your app. Users can sign in with them on that domain and all of its subdomains.
- he ja: Passkeys will work on
- he ja: The domain can't be changed once users have created passkeys. Pick the broadest domain you control.
- he ja: Your app domain

#### `components/pages/projects/$projectId/auth/policies/PasskeyRelyingPartyCard.tsx` (he 8, ja 8)

- he ja: From your platforms:
- he ja: Manage platforms
- he ja: No web platform on this domain yet.
- he ja: Passkeys are bound to the domain of your app, and work on your web platforms on that domain or its subdomains. A localhost web platform works without a domain for local development.
- he ja: Set a relying party ID to see where passkeys work.
- he ja: The Passkey auth method is enabled. Without a relying party ID that has a web platform, users cannot sign in with a passkey.
- he ja: The domain of the app where users sign in, not your Appwrite endpoint. It cannot change once users have passkeys.
- he ja: Where passkeys work

#### `components/pages/projects/$projectId/databases/Backups.tsx` (he 8, ja 8)

- he ja: Automated backup policies and manual backups to ensure your data stays safe.
- he ja: Create a backup policy to automate regular and secure data protection.
- he ja: Create a manual backup or set up a policy to get started.
- he ja: Create a new database from this archive; source remains unchanged.
- he ja: Create backup policies to automate regular and secure data protection for your databases.
- he ja: I understand that all current database data will be permanently replaced by this backup.
- he ja: Manual backups are retained forever unless manually deleted. Use for major data changes or rollback safeguards.
- he ja: Overwrite existing data with this backup. This cannot be undone.

#### `components/global/shared/VcsInstallationError.tsx` (he 7, ja 7)

- he ja: Another request is already refreshing this installation. Try again in a moment.
- he ja: Appwrite can no longer access this Git provider on your behalf. Reconnect the installation to restore access to your repositories.
- he ja: Could not reach the Git provider
- he ja: Reconnect installation
- he ja: Reconnect this Git installation
- he ja: This installation is being refreshed
- he ja: This is usually temporary. Try again in a moment.

#### `components/pages/projects/$projectId/sites/create/RepositoryConfigView.tsx` (he 7, ja 7)

- he ja: Configuration incomplete
- he ja: Enter a site name to continue.
- he ja: Enter a valid domain to continue.
- he ja: Reconnect the Git installation before you can deploy this repository.
- he ja: Repository unavailable
- he ja: Select a framework to continue.
- he ja: This repository could not be read, so its branches, directories and framework are unavailable and the site cannot be deployed yet.

#### `components/pages/projects/$projectId/sites/settings/AnalyticsCard.tsx` (he 7, ja 7)

- he ja: Analytics disabled
- he ja: Analytics enabled
- he ja: Disabled - no tracker is added. Existing analytics data is kept.
- he ja: Enabled - production pages include the tracker.
- he ja: Failed to update analytics
- he ja: Track pageviews and visitors without adding a script. Appwrite adds the analytics tracker to pages served on your production domains, and reports them on an analytics property named after the site. Preview deployments are not tracked.
- he ja: Web analytics

#### `components/pages/projects/$projectId/firewall/_components/UpdateRule.tsx` (he 6, ja 6)

- he ja: 1 (easiest) to 5 (hardest).
- he ja: Difficulty
- he ja: How long a visitor stays cleared after passing.
- he ja: Limit by
- he ja: Strategy
- he ja: TTL (seconds)

#### `components/pages/alternative-to/$competitor/_components/PostHogComparison.tsx` (he 5, ja 5)

- he ja: Appwrite answers traffic questions without identifying anyone. Questions about individual users need identity, which is what PostHog is built around.
- he ja: One pageview, default settings
- he ja: PostHog can be configured for cookieless tracking and IP discarding. Appwrite Analytics works this way out of the box, with no setting to forget.
- he ja: PostHog is a product toolkit built around identifying users. Appwrite Analytics answers the traffic questions most sites actually ask, cookieless and anonymous by default, with bots and AI agents in plain view and your backend and hosting in the same project.
- he ja: Question

#### `components/pages/products/features/analytics/AnalyticsPrivacyCatalog.tsx` (he 5, ja 5)

- he ja: Field
- he ja: One pageview
- he ja: Raw values are used in memory to derive what is stored, then dropped. Nothing personal reaches the database.
- he ja: Received
- he ja: Stored

#### `components/pages/projects/$projectId/analytics/_components/CustomEventsGuideDialog.tsx` (he 5, ja 5)

- he ja: Full setup guide
- he ja: Reserved names
- he ja: Send your first event
- he ja: Track custom events
- he ja: Track the actions that matter to your product, like sign-ups or purchases. Events you send show up in the Custom events card.

#### `components/pages/projects/$projectId/analytics/_components/EventsPanel.tsx` (he 5, ja 5)

- he ja: Filter by this event
- he ja: How to track events
- he ja: Learn how
- he ja: No custom events yet
- he ja: Track the actions that matter to your product, like sign-ups or purchases, and see them here.

#### `components/pages/projects/$projectId/auth/PermissionsEditor.tsx` (he 5, ja 5)

- he ja: Choose a user to see the team memberships you can add.
- he ja: Choose one or more team memberships to add permissions for.
- he ja: Loading memberships...
- he ja: Select Memberships
- he ja: Select memberships

#### `components/pages/projects/$projectId/auth/policies/Sessions.tsx` (he 5, ja 5)

- he ja: Account switching
- he ja: Allow account switching
- he ja: Failed to update account switching policy
- he ja: Let a browser or app stay signed in to several accounts at once and switch between them. Sessions are grouped in a device, with one active account at a time. When disabled, new devices cannot be created and each browser is limited to a single active session.
- he ja: Updated account switching policy

#### `components/pages/projects/$projectId/firewall/_components/RuleImpactPreview.tsx` (he 5, ja 5)

- he ja: A solved challenge clears the whole site, not a single path
- he ja: Breakdown unavailable
- he ja: Could not load this breakdown for the selected period.
- he ja: Preview unavailable: rules with this many conditions cannot be estimated from usage data. The rule will still enforce all conditions.
- he ja: over time

#### `components/pages/organizations/$orgId/billing/BillingAlertsSection.tsx` (he 4, ja 4)

- he ja: At least one role must receive budget alerts.
- he ja: Failed to update recipients
- he ja: Members with these roles are emailed when an alert fires.
- he ja: Recipients updated

#### `components/pages/products/features/analytics/AnalyticsMcpVisual.tsx` (he 4, ja 4)

- he ja: 3,740 bot visits on /pricing, 31% of its traffic. AggressiveScraper is up 340% on last week.
- he ja: Appwrite MCP · OAuth, no API keys
- he ja: Block it with a Firewall rule?
- he ja: Which bots hit /pricing this week? Anything worth blocking?

#### `components/pages/projects/$projectId/analytics/_components/BreakdownDialog.tsx` (he 4, ja 4)

- he ja: Filter loaded rows...
- he ja: No loaded rows match this filter
- he ja: all loaded
- he ja: loaded rows

#### `components/pages/projects/$projectId/analytics/_components/InstallTrackingDialog.tsx` (he 4, ja 4)

- he ja: Add to your app
- he ja: Add tracking to your app to start collecting visitors and events.
- he ja: Send events
- he ja: What the code does

#### `components/pages/projects/$projectId/analytics/add/View.tsx` (he 4, ja 4)

- he ja: Add this to your app, then open it so the first event reaches Appwrite.
- he ja: Decides which install snippet you get next. You can switch any time.
- he ja: My website
- he ja: Open dashboard

#### `components/pages/projects/$projectId/auth/Security.tsx` (he 4, ja 4)

- he ja: Choose which factors your users can use to complete a multi-factor authentication challenge. Recovery codes always remain available as a fallback.
- he ja: Failed to update MFA factors
- he ja: MFA factors
- he ja: Updated MFA factors

#### `components/pages/projects/$projectId/databases/mysql/Monitor.tsx` (he 4, ja 4)

- he ja: Client sessions grouped by user from information_schema.PROCESSLIST.
- he ja: Current session states from information_schema.PROCESSLIST.
- he ja: Currently active queries that have been running for more than 10 seconds.
- he ja: Sessions holding an open transaction without running a query. These can block vacuum and hold locks.

#### `components/pages/sales/SalesWizardFullscreen.tsx` (he 4, ja 4)

- he ja: Acme Corp
- he ja: O'Brien
- he ja: Walter
- he ja: walter@company.com

#### `lib/variables.ts` (he 4, ja 4)

- he ja: Variable key
- he ja: Variable key is required
- he ja: can only contain letters, digits and underscores, and cannot start with a digit
- he ja: is longer than 255 allowed characters

#### `components/pages/alternative-to/$competitor/_components/ClerkComparison.tsx` (he 3, ja 3)

- he ja: Appwrite Free
- he ja: Clerk Hobby
- he ja: Clerk Pro

#### `components/pages/projects/$projectId/analytics/_components/AnalyticsOverview.tsx` (he 3, ja 3)

- he ja: Alert me
- he ja: Loading analytics data
- he ja: Try a wider date range or fewer filters.

#### `components/pages/projects/$projectId/analytics/add/_components/EventAside.tsx` (he 3, ja 3)

- he ja: Install the snippet below and load a page. Events usually appear within a few seconds, or skip and check back later.
- he ja: Tracking works. Your dashboard is ready.
- he ja: Waiting for the first event…

#### `components/pages/projects/$projectId/apps/_components/PlatformDrawer.tsx` (he 3, ja 3)

- he ja: SHA-256 fingerprints of the keys your app is signed with, one per line. Passkeys work in builds signed with a listed key. Find them in Play Console under App integrity, or with ./gradlew signingReport.
- he ja: Signing certificate fingerprints
- he ja: {fingerprint} is not a SHA-256 fingerprint. Use 32 colon-separated hex pairs.

#### `components/pages/projects/$projectId/databases/mysql/_components/MysqlConnectDialog.tsx` (he 3, ja 3)

- he ja: MySQL connection URI for clients that accept a single connection string.
- he ja: What is mysql?
- he ja: mysql is the official MySQL command-line client. Use it to run SQL, inspect schemas, and explore your database from the terminal.

#### `components/pages/projects/$projectId/functions/GitSettingsCard.tsx` (he 3, ja 3)

- he ja: Repository details unavailable
- he ja: This function is still connected to its repository, but the repository details could not be loaded.
- he ja: this repository

#### `components/pages/projects/$projectId/functions/create/RepositoryConfigView.tsx` (he 3, ja 3)

- he ja: Appwrite could not read this repository, so the runtime was not detected and this function cannot be created from Git yet.
- he ja: Git connection needs attention
- he ja: Reconnect the Git installation before creating this function.

#### `components/pages/projects/$projectId/settings/migrations/ImportWizardView.tsx` (he 3, ja 3)

- he ja: Import all messages.
- he ja: Import all messaging providers and topics. Subscribers are included when Users is selected, since each subscriber belongs to a user.
- he ja: Include messages

#### `components/pages/projects/$projectId/sites/settings/SiteScopesCard.tsx` (he 3, ja 3)

- he ja: Failed to update scopes
- he ja: Scopes updated successfully
- he ja: Select scopes to grant the ephemeral key generated for every site build and SSR execution. It is best practice to allow only necessary permissions.

#### `components/global/shared/ConnectRepositorySection.tsx` (he 2, ja 2)

- he ja: Could not create the repository
- he ja: The repository was not created because Appwrite could not reach this Git installation.

#### `components/global/shared/RepositoryPicker.tsx` (he 2, ja 2)

- he ja: Filter organizations...
- he ja: No matches

#### `components/pages/alternative-to/$competitor/_components/AmplifyComparison.tsx` (he 2, ja 2)

- he ja: Appwrite Messaging
- he ja: Appwrite Pro

#### `components/pages/alternative-to/$competitor/_components/ConvexComparison.tsx` (he 2, ja 2)

- he ja: Appwrite Functions
- he ja: Convex Professional

#### `components/pages/organizations/$orgId/billing/change-plan/EstimatedTotalBox.tsx` (he 2, ja 2)

- he ja: Payment method not eligible
- he ja: Select a different payment method, or choose another plan.

#### `components/pages/products/features/analytics/AnalyticsAiTrafficVisual.tsx` (he 2, ja 2)

- he ja: AI channel
- he ja: People

#### `components/pages/products/features/analytics/AnalyticsCustomEventsVisual.tsx` (he 2, ja 2)

- he ja: By plan
- he ja: Custom events

#### `components/pages/products/features/analytics/AnalyticsDashboardVisual.tsx` (he 2, ja 2)

- he ja: Source is github.com
- he ja: vs previous

#### `components/pages/products/features/analytics/AnalyticsPlatformVisual.tsx` (he 2, ja 2)

- he ja: Same project, no keys to copy
- he ja: Your Site

#### `components/pages/products/features/analytics/AnalyticsServerSideVisual.tsx` (he 2, ja 2)

- he ja: Client and server events land in the same reports.
- he ja: One event stream

#### `components/pages/products/hero-art/AnalyticsHeroArt.tsx` (he 2, ja 2)

- he ja: 0 cookies
- he ja: AI agents labeled by name

#### `components/pages/projects/$projectId/analytics/_components/AnalyticsEmptyState.tsx` (he 2, ja 2)

- he ja: Analytics for your websites and apps. See who visits, where they come from, what they do, and how much of your traffic is bots.
- he ja: Understand your traffic

#### `components/pages/projects/$projectId/analytics/_components/AnalyticsValueMenu.tsx` (he 2, ja 2)

- he ja: Allow only this country
- he ja: Block this country

#### `components/pages/projects/$projectId/analytics/_components/LiveVisitors.tsx` (he 2, ja 2)

- he ja: Paused while this tab is hidden.
- he ja: Updates every

#### `components/pages/projects/$projectId/auth/PasskeyOrigins.tsx` (he 2, ja 2)

- he ja: (Android app)
- he ja: (any port)

#### `components/pages/projects/$projectId/databases/CreateDatabase.tsx` (he 2, ja 2)

- he ja: Create a new database to store and organize your data in tables.
- he ja: Database ID must be 1–36 characters, alphanumeric, underscore, hyphen, or period. Cannot start with a special character.

#### `components/pages/projects/$projectId/databases/mysql/_components/CreateTable.tsx` (he 2, ja 2)

- he ja: Add index
- he ja: Create a new table in

#### `components/pages/projects/$projectId/databases/mysql/_components/MysqlRoleDrawer.tsx` (he 2, ja 2)

- he ja: Create a MySQL role for RLS policies and database access.
- he ja: Update MySQL role attributes, limits, and membership.

#### `components/pages/projects/$projectId/databases/settings/DatabaseNameCard.tsx` (he 2, ja 2)

- he ja: Name must be at least 1 character
- he ja: Name must be no longer than 128 characters

#### `components/pages/projects/$projectId/shared/CreateGitDeploymentModal.tsx` (he 2, ja 2)

- he ja: Appwrite could not read this repository, so a deployment created now would fail to build.
- he ja: The Git installation could not be reached, so this deployment cannot be created.

#### `components/pages/projects/$projectId/sites/settings/GitRepositoryCard.tsx` (he 2, ja 2)

- he ja: Connected repository
- he ja: This site's repository details could not be loaded. Its Git connection is unchanged, but branch and root directory options are unavailable until access is restored.

#### `routes/_auth/auth.magic-url.tsx` (he 2, ja 2)

- he ja: The magic URL is invalid or has expired.
- he ja: The magic URL is missing required parameters.

#### `components/global/providers/BuildNotificationsProvider.tsx` (he 1, ja 1)

- he ja: Allow browser notifications to hear about build completion, even from another tab.

#### `components/global/shared/BranchSelector.tsx` (he 1, ja 1)

- he ja: Branches could not be loaded, so enter the branch name manually.

#### `components/pages/account/_components/AffiliatesOverview.tsx` (he 1, ja 1)

- he ja: Qualifying plan

#### `components/pages/alternative-to/$competitor/_components/Auth0Comparison.tsx` (he 1, ja 1)

- he ja: Auth0 B2C Essentials

#### `components/pages/alternative-to/$competitor/_components/CloudinaryComparison.tsx` (he 1, ja 1)

- he ja: Cloudinary Plus

#### `components/pages/alternative-to/$competitor/_components/ComparisonParts.tsx` (he 0, ja 1)

- ja: Appwrite vs

#### `components/pages/alternative-to/$competitor/_components/NetlifyComparison.tsx` (he 1, ja 1)

- he ja: Netlify Pro

#### `components/pages/organizations/$orgId/billing/change-plan/ConfirmDowngradeDeletes.tsx` (he 1, ja 1)

- he ja: Nothing is removed yet, you can still edit this selection before the plan change.

#### `components/pages/organizations/$orgId/marketplace/_components/MarketplaceAppImages.tsx` (he 1, ja 1)

- he ja: Screenshot {number} of {name}

#### `components/pages/organizations/$orgId/overview/View.tsx` (he 1, ja 1)

- he ja: Payment authentication is required

#### `components/pages/projects/$projectId/analytics/View.tsx` (he 1, ja 1)

- he ja: Last 30 days vs previous 30 days

#### `components/pages/projects/$projectId/analytics/_components/CompareControl.tsx` (he 1, ja 1)

- he ja: Compare with

#### `components/pages/projects/$projectId/analytics/_components/CountryMap.tsx` (he 1, ja 1)

- he ja: Fewer

#### `components/pages/projects/$projectId/analytics/_components/PropertyHeader.tsx` (he 1, ja 1)

- he ja: Back to analytics

#### `components/pages/projects/$projectId/analytics/_components/PropertySettings.tsx` (he 1, ja 1)

- he ja: Add tracking to your site or app with the Web or Flutter SDK, or send events over REST.

#### `components/pages/projects/$projectId/databases/ExportImportView.tsx` (he 1, ja 1)

- he ja: When you export a table to CSV or import data from a CSV file, those requests will be listed here.

#### `components/pages/projects/$projectId/databases/SchemaExport.tsx` (he 1, ja 1)

- he ja: Export your database structure in a format suitable for AI agents and IDEs like Cursor or Lovable.

#### `components/pages/projects/$projectId/databases/_components/CreateTableSimilar.tsx` (he 1, ja 1)

- he ja: Table ID must be 1–36 characters, alphanumeric, underscore, hyphen, or period. Cannot start with a special character.

#### `components/pages/projects/$projectId/databases/_components/ExportCsv.tsx` (he 1, ja 1)

- he ja: Choose columns and options for the export. The file will be prepared in the background and you can download it when ready.

#### `components/pages/projects/$projectId/databases/_components/ImportCsv.tsx` (he 1, ja 1)

- he ja: Choose a CSV file from your device or from a storage bucket. Only CSV files can be imported.

#### `components/pages/projects/$projectId/databases/_components/ProductDatabasesSection.tsx` (he 1, ja 1)

- he ja: Create a database from the create database wizard.

#### `components/pages/projects/$projectId/databases/documentsdb/Spreadsheet.tsx` (he 1, ja 1)

- he ja: Search related rows…

#### `components/pages/projects/$projectId/databases/mysql/MysqlConnectionDetails.tsx` (he 1, ja 1)

- he ja: Only MySQL system backends are running. Switch to Backends to inspect them.

#### `components/pages/projects/$projectId/databases/mysql/SqlWorkbench.tsx` (he 1, ja 1)

- he ja: Running query…

#### `components/pages/projects/$projectId/databases/mysql/_components/CreateSchema.tsx` (he 1, ja 1)

- he ja: Create a MySQL schema to organize related tables.

#### `components/pages/projects/$projectId/databases/mysql/_components/MysqlDatabaseDangerZoneCard.tsx` (he 1, ja 1)

- he ja: Permanently delete this database and all its data. This action cannot be undone.

#### `components/pages/projects/$projectId/databases/postgres/_components/PostgresSchemaEnumDrawer.tsx` (he 1, ja 1)

- he ja: Values

#### `components/pages/projects/$projectId/databases/postgres/_components/PostgresSchemaEnumsPanel.tsx` (he 1, ja 1)

- he ja: No description

#### `components/pages/projects/$projectId/firewall/_components/AddFirewallPresets.tsx` (he 1, ja 1)

- he ja: Allow API only from selected countries

#### `components/pages/projects/$projectId/firewall/_components/FirewallActionActivityChart.tsx` (he 1, ja 1)

- he ja: No activity for this period

#### `components/pages/projects/$projectId/firewall/create/View.tsx` (he 1, ja 1)

- he ja: Rule ID

#### `components/pages/projects/$projectId/functions/Domains.tsx` (he 1, ja 1)

- he ja: Failed to load domains

#### `components/pages/projects/$projectId/settings/Overview.tsx` (he 1, ja 1)

- he ja: Organization not found for this project

#### `components/pages/projects/$projectId/shared/MCPSection.tsx` (he 1, ja 1)

- he ja: select "appwrite", then "Authenticate"

#### `components/pages/secret/_components/SecretClosing.tsx` (he 1, ja 1)

- he ja: Case closed? That part is up to you.

#### `routes/_auth/auth.oauth2.success.tsx` (he 1, ja 1)

- he ja: You're now logged in


</details>