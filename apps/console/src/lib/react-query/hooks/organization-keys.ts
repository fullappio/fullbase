import { useMemo } from 'react'
import { useMutation, useQuery, useQueryClient, queryOptions } from '@tanstack/react-query'
import { ID, type ProjectKeyScopes } from '@appwrite.io/console'
import { sdk } from '@/lib/appwrite/sdk'
import { LONG_STALE_TIME } from './constants'
import { mapApiKeysFromResponse } from './projects'

/**
 * Project keys managed through the organization API.
 *
 * Routes: `/v1/organization/projects/:projectId/keys`. The Console SDK exposes
 * them on the organization service, which sends `X-Appwrite-Organization`.
 */
export async function fetchOrganizationApiKeys(
  organizationId: string,
  projectId: string,
) {
  if (!organizationId || !projectId) {
    throw new Error('Organization ID and project ID are required')
  }
  return sdk.forConsole
    .organization(organizationId)
    .listProjectKeys({ projectId, total: true })
}

export async function fetchOrganizationApiKey(
  organizationId: string,
  projectId: string,
  keyId: string,
) {
  if (!organizationId || !projectId || !keyId) {
    throw new Error('Organization ID, project ID and API key ID are required')
  }
  return sdk.forConsole
    .organization(organizationId)
    .getProjectKey({ projectId, keyId })
}

export function organizationApiKeysQueryOptions(
  organizationId: string | null | undefined,
  projectId: string | null | undefined,
) {
  return queryOptions({
    queryKey: ['apiKeys', 'organization', organizationId, projectId],
    queryFn: () => fetchOrganizationApiKeys(organizationId!, projectId!),
    enabled: !!organizationId && !!projectId,
    staleTime: LONG_STALE_TIME,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })
}

export type OrganizationApiKeysResponseRaw = Awaited<
  ReturnType<typeof fetchOrganizationApiKeys>
>

export function useOrganizationApiKeys(
  organizationId: string | undefined,
  projectId: string | undefined,
  options?: { initialData?: OrganizationApiKeysResponseRaw | null },
) {
  const {
    data: apiKeysData,
    isLoading,
    error,
    refetch,
  } = useQuery({
    ...organizationApiKeysQueryOptions(organizationId, projectId),
    initialData: options?.initialData ?? undefined,
    initialDataUpdatedAt: options?.initialData ? 1 : 0,
  })

  const apiKeys = useMemo(
    () => mapApiKeysFromResponse(apiKeysData ?? null),
    [apiKeysData],
  )

  return {
    apiKeys,
    isLoading,
    error,
    refetch,
  }
}

export function useCreateOrganizationApiKey(
  organizationId: string | null | undefined,
  projectId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: async ({
      name,
      scopes,
      expire,
    }: {
      name: string
      scopes?: string[]
      expire?: string
    }) => {
      if (!organizationId || !projectId) {
        throw new Error('Organization ID and project ID are required')
      }
      if (!name.trim()) {
        throw new Error('API key name is required')
      }
      return await sdk.forConsole
        .organization(organizationId)
        .createProjectKey({
          projectId,
          keyId: ID.unique(),
          name: name.trim(),
          scopes: (scopes ?? []) as ProjectKeyScopes[],
          expire,
        })
    },
    onSuccess: async () => {
      await queryClient.refetchQueries({
        queryKey: ['apiKeys', 'organization', organizationId, projectId],
      })
    },
  })
}

export function useUpdateOrganizationApiKey(
  organizationId: string | null | undefined,
  projectId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: async ({
      keyId,
      name,
      scopes,
      expire,
    }: {
      keyId: string
      name: string
      scopes?: string[]
      expire?: string
    }) => {
      if (!organizationId || !projectId) {
        throw new Error('Organization ID and project ID are required')
      }
      if (!keyId) {
        throw new Error('API key ID is required')
      }
      if (!name.trim()) {
        throw new Error('API key name is required')
      }
      return await sdk.forConsole
        .organization(organizationId)
        .updateProjectKey({
          projectId,
          keyId,
          name: name.trim(),
          scopes: (scopes ?? []) as ProjectKeyScopes[],
          expire,
        })
    },
    onSuccess: async () => {
      await queryClient.refetchQueries({
        queryKey: ['apiKeys', 'organization', organizationId, projectId],
      })
    },
  })
}

export function useDeleteOrganizationApiKey(
  organizationId: string | null | undefined,
  projectId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: async (keyId: string) => {
      if (!organizationId || !projectId) {
        throw new Error('Organization ID and project ID are required')
      }
      if (!keyId) {
        throw new Error('API key ID is required')
      }
      return await sdk.forConsole
        .organization(organizationId)
        .deleteProjectKey({ projectId, keyId })
    },
    onSuccess: async () => {
      await queryClient.refetchQueries({
        queryKey: ['apiKeys', 'organization', organizationId, projectId],
        type: 'all',
      })
    },
  })
}

export function mapOrganizationApiKeysFromResponse(
  apiKeysData: { keys?: unknown[] } | null,
) {
  return mapApiKeysFromResponse(apiKeysData)
}