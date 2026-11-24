import { createFileRoute, Outlet, redirect } from '@tanstack/react-router'
import { isCloudProfile } from '@/lib/console-profiles'

export const Route = createFileRoute('/_public/projects/$projectId/stores')({
  // Distribution ("stores") uses the Cloud `apps` service. Deny the route on
  // self-hosted before any child loader can call that API.
  beforeLoad: ({ params }) => {
    if (!isCloudProfile()) {
      throw redirect({
        to: '/projects/$projectId/overview',
        params: { projectId: params.projectId },
        replace: true,
      })
    }
  },
  component: StoresLayout,
})

function StoresLayout() {
  return <Outlet />
}
