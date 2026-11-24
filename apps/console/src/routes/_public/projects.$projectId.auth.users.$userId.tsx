import { createFileRoute } from '@tanstack/react-router'
import { z } from 'zod'
import { View } from '@/components/pages/projects/$projectId/auth/users/View'
import { SecurityView } from '@/components/pages/projects/$projectId/auth/users/Security'
import { projectQueryOptions } from '@/lib/react-query/hooks'
import { fetchUser, fetchUserMFAFactors } from '@/lib/react-query/hooks/users'
import {
  userPasskeysQueryOptions,
  userRecoveryCodesQueryOptions,
} from '@/lib/react-query/hooks/user-security'
import { pageTitle } from '@/lib/utils/page-title'

/**
 * `?view=security` opens the admin security screen for this user (passkeys
 * and MFA recovery codes). It stays on the user URL so the project, auth and
 * user context is shared with the rest of the detail tabs.
 */
const userDetailSearchSchema = z.object({
  view: z.enum(['security']).optional().catch(undefined),
})

export const Route = createFileRoute(
  '/_public/projects/$projectId/auth/users/$userId',
)({
  validateSearch: userDetailSearchSchema,
  loaderDeps: ({ search }) => search,
  head: ({ loaderData }) => ({
    meta: [
      {
        title: pageTitle(
          loaderData?.user?.name ?? loaderData?.user?.email ?? 'User',
          'Auth',
        ),
      },
    ],
  }),
  loader: async ({ params, context, deps }) => {
    // Only run on client side (SDK requires browser environment)
    if (typeof window === 'undefined') {
      return
    }

    const { projectId, userId } = params
    const { queryClient } = context

    if (projectId && userId) {
      // Fetch project first so setProjectRegion runs and project-scoped calls use the correct regional endpoint
      await queryClient.ensureQueryData(projectQueryOptions(projectId))
      // Fetch critical data before rendering to prevent layout shifts
      const critical: Promise<unknown>[] = [
        // Fetch user - blocks navigation until ready
        queryClient.fetchQuery({
          queryKey: ['user', 'project', projectId, userId],
          queryFn: () => fetchUser(projectId, userId),
          staleTime: 30 * 1000,
        }),
        // Fetch MFA factors - blocks navigation until ready
        queryClient.fetchQuery({
          queryKey: ['user', 'mfa-factors', 'project', projectId, userId],
          queryFn: () => fetchUserMFAFactors(projectId, userId),
          staleTime: 30 * 1000,
        }),
      ]
      // The security view is the only tab that reads passkeys and recovery
      // codes; skip those two calls on the overview and the other tabs.
      if (deps.view === 'security') {
        critical.push(
          queryClient
            .ensureQueryData(userPasskeysQueryOptions(projectId, userId))
            .catch(() => undefined),
          queryClient
            .ensureQueryData(userRecoveryCodesQueryOptions(projectId, userId))
            .catch(() => undefined),
        )
      }
      await Promise.all(critical)
      const user = queryClient.getQueryData<
        Awaited<ReturnType<typeof fetchUser>>
      >(['user', 'project', projectId, userId])
      return { user }
    }
  },
  component: UserDetailPage,
})

function UserDetailPage() {
  const params = Route.useParams()
  const { view } = Route.useSearch()
  if (view === 'security') {
    return (
      <SecurityView
        key={`user-security-${params.projectId}-${params.userId}`}
        projectId={params.projectId}
        userId={params.userId}
      />
    )
  }
  return <View key={`user-${params.projectId}-${params.userId}`} />
}
