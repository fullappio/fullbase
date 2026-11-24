import { mergeDictionaries } from '../merge'
import { heFallbacksDictionary } from './fallbacks'
import { heDatabasesDictionary } from './databases'
import { heSitesDictionary } from './sites'
import { heFunctionsDictionary } from './functions'
import { heAuthStorageDictionary } from './auth-storage'
import { heProjectMiscDictionary } from './project-misc'
import { heOrganizationsDictionary } from './organizations'
import { heAccountGlobalDictionary } from './account-global'
import { heSharedUiDictionary } from './shared-ui'
import { heMarketingDictionary } from './marketing'
import { heProductPagesDictionary } from './product-pages'
import { hePricingDictionary } from './pricing'
import { heVideosDictionary } from './videos'
import { heReviewsDictionary } from './reviews'
import { heAlternativesDictionary } from './alternatives'
import { heEnterpriseDictionary } from './enterprise'
import { heSolutionsDictionary } from './solutions'
import { heCampaignsDictionary } from './campaigns'

/**
 * Merged Hebrew dictionary keyed by English source strings.
 * `mergeDictionaries` throws in development when two files define the same key
 * with different values; run `scripts/i18n-check-dictionaries.ts` before push.
 */
export const heDictionary: Record<string, string> = mergeDictionaries('he', [
  // English fallbacks first: a real translation in any domain file wins.
  heFallbacksDictionary,
  heCampaignsDictionary,
  heEnterpriseDictionary,
  heSolutionsDictionary,
  heAlternativesDictionary,
  heMarketingDictionary,
  heProductPagesDictionary,
  hePricingDictionary,
  heSharedUiDictionary,
  heAccountGlobalDictionary,
  heOrganizationsDictionary,
  heProjectMiscDictionary,
  heAuthStorageDictionary,
  heFunctionsDictionary,
  heSitesDictionary,
  heDatabasesDictionary,
  heVideosDictionary,
  heReviewsDictionary,
])