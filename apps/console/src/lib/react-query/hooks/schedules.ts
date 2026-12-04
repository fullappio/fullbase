/**
 * React Query hooks for project schedules.
 *
 * The Worker serves list, create and get for `/v1/projects/:projectId/schedules`.
 * Update and delete are not implemented, so the screen only offers creation and
 * inspection and renders the missing actions as disabled.
 */

import { queryOptions, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Query, ScheduleResourceType, type Models } from '@appwrite.io/console'
import { sdk } from '@/lib/appwrite/sdk'
import { DEFAULT_STALE_TIME } from './constants'

export const schedulesKeys = {
  all: ['schedules'] as const,
  project: (projectId: string | null | undefined) =>
    [...schedulesKeys.all, 'project', projectId] as const,
  detail: (projectId: string | null | undefined, scheduleId: string) =>
    [...schedulesKeys.project(projectId), 'detail', scheduleId] as const,
}

export async function fetchSchedules(
  projectId: string,
): Promise<Models.ScheduleList> {
  if (!projectId) {
    throw new Error('Project ID is required')
  }

  return await sdk.forConsole.projects.listSchedules({
    projectId,
    queries: [Query.orderDesc('$createdAt'), Query.limit(100)],
    total: true,
  })
}

export function schedulesQueryOptions(projectId: string | null | undefined) {
  return queryOptions({
    queryKey: schedulesKeys.project(projectId),
    queryFn: () => fetchSchedules(projectId!),
    enabled: !!projectId,
    staleTime: DEFAULT_STALE_TIME,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })
}

export function useSchedules(projectId: string | null | undefined) {
  const { data, isLoading, isFetching, error, refetch } = useQuery(
    schedulesQueryOptions(projectId),
  )

  return {
    schedules: data?.schedules ?? [],
    total: data?.total ?? 0,
    isLoading,
    isFetching,
    error,
    refetch,
  }
}

export async function fetchSchedule(
  projectId: string,
  scheduleId: string,
): Promise<Models.Schedule> {
  if (!projectId || !scheduleId) {
    throw new Error('Project ID and schedule ID are required')
  }

  return await sdk.forConsole.projects.getSchedule({ projectId, scheduleId })
}

export function scheduleQueryOptions(
  projectId: string | null | undefined,
  scheduleId: string | null | undefined,
) {
  return queryOptions({
    queryKey: schedulesKeys.detail(projectId, scheduleId ?? ''),
    queryFn: () => fetchSchedule(projectId!, scheduleId!),
    enabled: !!projectId && !!scheduleId,
    staleTime: DEFAULT_STALE_TIME,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })
}

export function useSchedule(
  projectId: string | null | undefined,
  scheduleId: string | null | undefined,
) {
  return useQuery(scheduleQueryOptions(projectId, scheduleId))
}

export type CreateScheduleInput = {
  resourceType: 'function' | 'execution' | 'message'
  resourceId: string
  schedule?: string
  interval?: number
  active?: boolean
  data?: string
}

export function useCreateSchedule(projectId: string | null | undefined) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: async (input: CreateScheduleInput) => {
      if (!projectId) {
        throw new Error('Project ID is required')
      }
      if (!input.resourceId.trim()) {
        throw new Error('Resource ID is required')
      }

      return await sdk.forConsole.projects.createSchedule({
        projectId,
        resourceType: input.resourceType as ScheduleResourceType,
        resourceId: input.resourceId.trim(),
        schedule: input.schedule?.trim() || undefined,
        interval: input.interval ?? 0,
        active: input.active ?? false,
        // The form has already checked that the text is JSON.
        data: input.data ? (JSON.parse(input.data) as object) : undefined,
      })
    },
    onSuccess: async () => {
      await queryClient.refetchQueries({
        queryKey: schedulesKeys.project(projectId),
      })
    },
  })
}