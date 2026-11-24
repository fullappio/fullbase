import { mergeDictionaries } from '../merge'
import { jaFallbacksDictionary } from './fallbacks'
import { jaDatabasesDictionary } from './databases'
import { jaSitesDictionary } from './sites'
import { jaFunctionsDictionary } from './functions'
import { jaAuthStorageDictionary } from './auth-storage'
import { jaProjectMiscDictionary } from './project-misc'
import { jaOrganizationsDictionary } from './organizations'
import { jaAccountGlobalDictionary } from './account-global'
import { jaSharedUiDictionary } from './shared-ui'
import { jaMarketingDictionary } from './marketing'
import { jaProductPagesDictionary } from './product-pages'
import { jaPricingDictionary } from './pricing'
import { jaVideosDictionary } from './videos'
import { jaReviewsDictionary } from './reviews'
import { jaAlternativesDictionary } from './alternatives'
import { jaEnterpriseDictionary } from './enterprise'
import { jaSolutionsDictionary } from './solutions'
import { jaCampaignsDictionary } from './campaigns'

/**
 * Merged Japanese dictionary keyed by English source strings.
 * `mergeDictionaries` throws in development when two files define the same key
 * with different values; run `scripts/i18n-check-dictionaries.ts` before push.
 */
export const jaDictionary: Record<string, string> = mergeDictionaries('ja', [
  // English fallbacks first: a real translation in any domain file wins.
  jaFallbacksDictionary,
  jaCampaignsDictionary,
  jaEnterpriseDictionary,
  jaSolutionsDictionary,
  jaAlternativesDictionary,
  jaMarketingDictionary,
  jaProductPagesDictionary,
  jaPricingDictionary,
  jaSharedUiDictionary,
  jaAccountGlobalDictionary,
  jaOrganizationsDictionary,
  jaProjectMiscDictionary,
  jaAuthStorageDictionary,
  jaFunctionsDictionary,
  jaSitesDictionary,
  jaDatabasesDictionary,
  jaVideosDictionary,
  jaReviewsDictionary,
])