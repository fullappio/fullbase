/**
 * English source fallbacks for strings that have no translation yet.
 *
 * `translateText()` already falls back to the English key, so these
 * entries do not change rendering. They make the gap explicit and keep
 * the merged key set stable until a real translation lands. Replace a
 * value with the translated string, do not add a second entry.
 *
 * The list covers the top missing surfaces reported in
 * docs/console-ui-quality.md section 3.2. This file is spread first in
 * `index.ts`, so a translation in any domain file wins over the fallback.
 */
export const jaFallbacksDictionary: Record<string, string> = {
  // components/global/auth/OAuth2ConsentCard.tsx
  'view your identity': 'view your identity',
  'fully manage your Appwrite account': 'fully manage your Appwrite account',
  'access the projects you choose': 'access the projects you choose',
  'manage the organizations you choose': 'manage the organizations you choose',
  'is requesting access to your Appwrite account.':
    'is requesting access to your Appwrite account.',
  'Allow all': 'Allow all',
  'Allow access to': 'Allow access to',
  'Read + Write': 'Read + Write',
  'Full access': 'Full access',
  'Custom access': 'Custom access',
  'will be able to manage your organizations, projects, and their data on your behalf.':
    'will be able to manage your organizations, projects, and their data on your behalf.',
  'only gets the permissions you selected below.':
    'only gets the permissions you selected below.',
  'Customize access': 'Customize access',
  'You can limit': 'You can limit',
  'to specific projects and actions.': 'to specific projects and actions.',
  'Limit every selected permission to viewing data - nothing can be created, changed, or deleted.':
    'Limit every selected permission to viewing data - nothing can be created, changed, or deleted.',
  'Basic identity': 'Basic identity',
  'is always shared so': 'is always shared so',
  'can recognize your account.': 'can recognize your account.',
  'Select at least one permission.': 'Select at least one permission.',
  'Your selection was too long to grant scope-by-scope, so a fully selected tier was granted as full tier access instead.':
    'Your selection was too long to grant scope-by-scope, so a fully selected tier was granted as full tier access instead.',
  'Choose which projects': 'Choose which projects',
  'can access.': 'can access.',
  'Pick at least one project, or': 'Pick at least one project, or',
  'gets no project access.': 'gets no project access.',
  'Organization access': 'Organization access',
  'Choose which organizations': 'Choose which organizations',
  'Pick at least one organization, or': 'Pick at least one organization, or',
  'gets no organization access.': 'gets no organization access.',
  "You'll be returned to": "You'll be returned to",
  'After authorizing, return to your device':
    'After authorizing, return to your device',
  'You can revoke access anytime': 'You can revoke access anytime',
  'Copy scope': 'Copy scope',

  // components/global/auth/OAuth2OutcomeCard.tsx
  'No access was granted to': 'No access was granted to',
  'Return to': 'Return to',
  'to continue. If it didn’t open automatically, use the button below.':
    'to continue. If it didn’t open automatically, use the button below.',
  'to continue. You can close this tab.':
    'to continue. You can close this tab.',
  'application': 'application',
  'was not given access to your account':
    'was not given access to your account',

  // components/global/auth/OAuth2RelayCard.tsx
  'If you are not redirected, please click on the following':
    'If you are not redirected, please click on the following',
  'link': 'link',
  'Your OAuth login flow is missing a proper redirect URL. Please check the':
    'Your OAuth login flow is missing a proper redirect URL. Please check the',
  'OAuth docs': 'OAuth docs',
  'and send request for new session with a valid callback URL.':
    'and send request for new session with a valid callback URL.',

  // components/global/auth/OAuth2ResourceSelector.tsx
  'Specific': 'Specific',
  'by name': 'by name',
  'No matching': 'No matching',
  'Type to search': 'Type to search',

  // components/pages/projects/$projectId/analytics/_components/TrafficSplit.tsx
  'Other bots': 'Other bots',
  'Humans vs bots': 'Humans vs bots',
  'People versus automated traffic, split by bot type':
    'People versus automated traffic, split by bot type',
  'Measure': 'Measure',
  'Show humans only': 'Show humans only',
  'pts': 'pts',
  'Show bots only': 'Show bots only',
  'No traffic in this range': 'No traffic in this range',
  'Click to remove filter': 'Click to remove filter',
  'Click to filter': 'Click to filter',
  'By type': 'By type',
  'Filter by this category': 'Filter by this category',
  'Top agents': 'Top agents',
  'No named agents in this range': 'No named agents in this range',
  'Filter by this bot': 'Filter by this bot',
  'Exclude humans': 'Exclude humans',
  'Exclude bots': 'Exclude bots',
  'Copy count': 'Copy count',
  'Copy share': 'Copy share',

  // components/pages/projects/$projectId/analytics/_components/ExportMenu.tsx
  'Your browser does not support creating compressed archives.':
    'Your browser does not support creating compressed archives.',
  'Preparing data export...': 'Preparing data export...',
  'Preparing report...': 'Preparing report...',
  'Data export downloaded': 'Data export downloaded',
  'Report downloaded': 'Report downloaded',
  'breakdowns were not included. See the README for details.':
    'breakdowns were not included. See the README for details.',
  'Uses the current date range, filters and comparison':
    'Uses the current date range, filters and comparison',
  'CSV data': 'CSV data',
  'Summary, time series and all breakdowns (.tar.gz)':
    'Summary, time series and all breakdowns (.tar.gz)',
  'PDF report': 'PDF report',
  'Key metrics, trends and top breakdowns':
    'Key metrics, trends and top breakdowns',

  // components/pages/projects/$projectId/reviews/_components/Credits.tsx
  'Extra review credits turned on': 'Extra review credits turned on',
  'Extra review credits turned off': 'Extra review credits turned off',
  'Failed to update extra review credits':
    'Failed to update extra review credits',
  'Review credits this cycle (this project)':
    'Review credits this cycle (this project)',
  'Review credits this cycle': 'Review credits this cycle',
  'All included credits are used. New pull requests are not reviewed until the next billing cycle, or until you turn on extra credits.':
    'All included credits are used. New pull requests are not reviewed until the next billing cycle, or until you turn on extra credits.',
  'All included credits are used. New pull requests are not reviewed until the next billing cycle or an upgrade.':
    'All included credits are used. New pull requests are not reviewed until the next billing cycle or an upgrade.',
  '{extra} extra credits so far, about ${cost} on your next invoice.':
    '{extra} extra credits so far, about ${cost} on your next invoice.',
  'Extra credits past the allowance are billed with your usage, up to your budget cap.':
    'Extra credits past the allowance are billed with your usage, up to your budget cap.',
  'Reviews stop when the included credits are used, so you are never billed for extra credits.':
    'Reviews stop when the included credits are used, so you are never billed for extra credits.',
  'A normal review costs 50 credits. Answers to comments are free.':
    'A normal review costs 50 credits. Answers to comments are free.',
  'Buy extra credits': 'Buy extra credits',
  'Manage budget': 'Manage budget',
  'Upgrade for more credits': 'Upgrade for more credits',

  // components/pages/organizations/$orgId/billing/ChangePlanWizardFullscreen.tsx
  'This organization is managed by Appwrite. Contact support to change plans.':
    'This organization is managed by Appwrite. Contact support to change plans.',
  'Select a plan to continue.': 'Select a plan to continue.',
  'Add a payment method.': 'Add a payment method.',
  'Finish adding your payment method.': 'Finish adding your payment method.',
  'Enter an organization name.': 'Enter an organization name.',
  'You already have a free organization.':
    'You already have a free organization.',
  'Select a different plan to continue.':
    'Select a different plan to continue.',
  'Resolve the issues listed above to continue.':
    'Resolve the issues listed above to continue.',
  'Finish adjusting your organization for the target plan.':
    'Finish adjusting your organization for the target plan.',
  'Tell us why you are downgrading.': 'Tell us why you are downgrading.',
  'This plan change is blocked': 'This plan change is blocked',
  'The selected plan does not support the':
    'The selected plan does not support the',
  'addon. Remove it before changing plans.':
    'addon. Remove it before changing plans.',
  'could not be checked against the new plan limits.':
    'could not be checked against the new plan limits.',

  // components/pages/projects/$projectId/sites/_components/SiteAnalyticsCard.tsx
  'View analytics for this source': 'View analytics for this source',
  'Not tracking this site yet': 'Not tracking this site yet',
  'Top sources': 'Top sources',
  'None yet': 'None yet',
  'See who visits {site}': 'See who visits {site}',
  'Waiting for the first visitor': 'Waiting for the first visitor',
  'Install tracking and load a page on the site.':
    'Install tracking and load a page on the site.',
  'View analytics': 'View analytics',
  'Creates a property for this domain, then shows a one-line install.':
    'Creates a property for this domain, then shows a one-line install.',
  'Add a domain to this site first.': 'Add a domain to this site first.',
  'Add analytics': 'Add analytics',
  'This site has no domain yet.': 'This site has no domain yet.',

  // components/pages/projects/$projectId/firewall/_components/ConditionsBuilder.tsx
  'e.g. US': 'e.g. US',
  'e.g. EU': 'e.g. EU',
  'Select a continent': 'Select a continent',
  'e.g. api.example.com': 'e.g. api.example.com',
  'e.g. London': 'e.g. London',
  'e.g. California': 'e.g. California',
  'e.g. Windows': 'e.g. Windows',
  'e.g. Chrome': 'e.g. Chrome',
  'Sites requests have no user session. Remove this condition or pick another.':
    'Sites requests have no user session. Remove this condition or pick another.',
  'Empty for guests and API keys. Add an "Is empty" condition in a separate rule to block them too.':
    'Empty for guests and API keys. Add an "Is empty" condition in a separate rule to block them too.',
  'Read from the user JWT (x-appwrite-user-jwt) on the request. Empty when the request has none.':
    'Read from the user JWT (x-appwrite-user-jwt) on the request. Empty when the request has none.',

  // components/global/shared/ConsoleAccountSwitcherDialog.tsx
  'Could not switch account.': 'Could not switch account.',
  'Could not add an account.': 'Could not add an account.',
  'Could not sign out of all accounts.': 'Could not sign out of all accounts.',
  'Stay signed in to several Console accounts on this browser and switch the active one. Signing in another account adds it here instead of replacing this one.':
    'Stay signed in to several Console accounts on this browser and switch the active one. Signing in another account adds it here instead of replacing this one.',
  'Could not load your accounts.': 'Could not load your accounts.',
  'No accounts are signed in on this browser yet.':
    'No accounts are signed in on this browser yet.',
  'Switch': 'Switch',
  'Add another account': 'Add another account',
  'Sign out of all accounts': 'Sign out of all accounts',

  // components/pages/account/Applications.tsx
  'Client URL': 'Client URL',
  'Token has been revoked': 'Token has been revoked',
  'Failed to revoke token': 'Failed to revoke token',
  'Loading tokens': 'Loading tokens',
  'No active tokens for this authorization.':
    'No active tokens for this authorization.',
  'Hide authorization details': 'Hide authorization details',
  'Show authorization details': 'Show authorization details',
  'authorizations and their active tokens. You may need to authorize it again to use it.':
    'authorizations and their active tokens. You may need to authorize it again to use it.',
  'Are you sure you want to revoke access for this application? All of its active tokens will stop working, and you may need to authorize it again to use it.':
    'Are you sure you want to revoke access for this application? All of its active tokens will stop working, and you may need to authorize it again to use it.',

  // components/pages/projects/$projectId/sites/settings/GitSilentModeCard.tsx
  'Deploy on push': 'Deploy on push',
  'Build every push that matches your branch and path rules. When off, deploy from Create deployment.':
    'Build every push that matches your branch and path rules. When off, deploy from Create deployment.',
  'Post build summaries': 'Post build summaries',
  'One summary per pull request with the build status and preview link, kept up to date.':
    'One summary per pull request with the build status and preview link, kept up to date.',
  'Needs deploy on push. Manual deployments have no pull request.':
    'Needs deploy on push. Manual deployments have no pull request.',
  'Report commit status': 'Report commit status',
  'Show building, passed or failed on each commit. Can be required in branch protection.':
    'Show building, passed or failed on each commit. Can be required in branch protection.',
  'Needs deploy on push. Manual deployments choose whether to go live.':
    'Needs deploy on push. Manual deployments choose whether to go live.',
  'Pushes to this branch go live. Other branches get preview deployments.':
    'Pushes to this branch go live. Other branches get preview deployments.',
  'Git automation': 'Git automation',
  'Choose what happens when you push to the connected repository.':
    'Choose what happens when you push to the connected repository.',
}
