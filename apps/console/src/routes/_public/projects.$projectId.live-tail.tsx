import { createFileRoute, redirect } from '@tanstack/react-router'
import { View } from '@/components/pages/projects/$projectId/live-tail/View'
import { canAccessProjectLiveTail } from '@/lib/console-rbac-loader'
import { pageTitle } from '@/lib/utils/page-title'

export const Route = createFileRoute('/_public/projects/$projectId/live-tail')({
  head: () => ({ meta: [{ title: pageTitle('Live tail') }] }),
  loader: async ({ params, context }) => {
    if (typeof window === 'undefined') return
    const { projectId } = params
    const { queryClient } = context
    if (!projectId) return

    const canAccess = await canAccessProjectLiveTail(
      queryClient,
      projectId,
    )
    if (!canAccess) {
      throw redirect({
        to: '/projects/$projectId/overview',
        params: { projectId },
        replace: true,
      })
    }
  },
  component: LiveTailPage,
})

function LiveTailPage() {
  const { projectId } = Route.useParams()
  return <View key={`live-tail-${projectId}`} projectId={projectId} />
}