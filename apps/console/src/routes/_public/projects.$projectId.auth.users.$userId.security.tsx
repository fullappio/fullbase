import { createFileRoute } from '@tanstack/react-router'
import { View } from '@/components/pages/projects/$projectId/auth/users/View'
import { projectQueryOptions } from '@/lib/react-query/hooks'
import { fetchUser, fetchUserMFAFactors } from '@/lib/react-query/hooks/users'
import {
  userPasskeysQueryOptions,
  userRecoveryCodesQueryOptions,
} from '@/lib/react-query/hooks/user-security'
import { pageTitle } from '@/lib/utils/page-title'

type LoaderData = { user?: { name?: string; email?: string } }

export const Route = createFileRoute(
  '/_public/projects/$projectId/auth/users/$userId/security',
)({
  head: ({ loaderData }) => {
    // The router infers this loader's data as `never`; name the shape it returns.
    const user = (loaderData as LoaderData | undefined)?.user
    return {
      meta: [
        { title: pageTitle(user?.name ?? user?.email ?? 'User', 'Auth') },
      ],
    }
  },
  loader: async ({ params, context }) => {
    // Only run on client side (SDK requires browser environment)
    if (typeof window === 'undefined') {
      return
    }

    const { projectId, userId } = params
    const { queryClient } = context

    if (projectId && userId) {
      // Fetch project first so setProjectRegion runs and project-scoped calls use the correct regional endpoint
      await queryClient.ensureQueryData(projectQueryOptions(projectId))
      await Promise.all([
        queryClient.fetchQuery({
          queryKey: ['user', 'project', projectId, userId],
          queryFn: () => fetchUser(projectId, userId),
          staleTime: 30 * 1000,
        }),
        queryClient.fetchQuery({
          queryKey: ['user', 'mfa-factors', 'project', projectId, userId],
          queryFn: () => fetchUserMFAFactors(projectId, userId),
          staleTime: 30 * 1000,
        }),
      ])
      // Both cards render their own retry state, so a failed read must not
      // replace the whole tab with the router error boundary.
      await Promise.allSettled([
        queryClient.ensureQueryData(
          userPasskeysQueryOptions(projectId, userId),
        ),
        queryClient.ensureQueryData(
          userRecoveryCodesQueryOptions(projectId, userId),
        ),
      ])
      const user = queryClient.getQueryData<{ name?: string; email?: string }>([
        'user',
        'project',
        projectId,
        userId,
      ])
      return { user }
    }
  },
  component: UserSecurityPage,
})

function UserSecurityPage() {
  return <View />
}
