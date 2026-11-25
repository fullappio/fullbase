/**
 * React Query hooks for project onboarding stages.
 *
 * `GET /v1/projects/:projectId/stages` lists every SDK method stage and
 * `PATCH .../stages/:stageId` can only mark a pending stage as skipped.
 * The screen renders completed stages without actions because the Worker has
 * no reset route.
 */

import { queryOptions, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import type { Models } from '@appwrite.io/console'
import { sdk } from '@/lib/appwrite/sdk'
import { DEFAULT_STALE_TIME } from './constants'

export const stagesKeys = {
  all: ['stages'] as const,
  project: (projectId: string | null | undefined) =>
    [...stagesKeys.all, 'project', projectId] as const,
}

export async function fetchStages(
  projectId: string,
): Promise<Models.StageList> {
  if (!projectId) {
    throw new Error('Project ID is required')
  }

  return await sdk.forConsole.projects.listStages({ projectId })
}

export function stagesQueryOptions(projectId: string | null | undefined) {
  return queryOptions({
    queryKey: stagesKeys.project(projectId),
    queryFn: () => fetchStages(projectId!),
    enabled: !!projectId,
    staleTime: DEFAULT_STALE_TIME,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })
}

export function useStages(projectId: string | null | undefined) {
  const { data, isLoading, isFetching, error, refetch } = useQuery(
    stagesQueryOptions(projectId),
  )

  return {
    stages: data?.stages ?? [],
    isLoading,
    isFetching,
    error,
    refetch,
  }
}

export function useUpdateStage(projectId: string | null | undefined) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: async ({
      stageId,
      skip = true,
    }: {
      stageId: string
      skip?: boolean
    }) => {
      if (!projectId) {
        throw new Error('Project ID is required')
      }
      if (!stageId) {
        throw new Error('Stage ID is required')
      }

      return await sdk.forConsole.projects.updateStage({
        projectId,
        stageId,
        skip,
      })
    },
    onSuccess: async () => {
      await queryClient.refetchQueries({
        queryKey: stagesKeys.project(projectId),
      })
    },
  })
}