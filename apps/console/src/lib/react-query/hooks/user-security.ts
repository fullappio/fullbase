/**
 * React Query hooks for the admin security surface of a project user:
 * passkeys and MFA recovery codes.
 *
 * The Worker serves these under `/v1/users/:userId/passkeys*` and
 * `/v1/users/:userId/mfa/recovery-codes`; the routes are admin-only
 * (`users.read` / `users.write`), so there is no equivalent in the account
 * self-service hooks.
 */

import {
  queryOptions,
  useMutation,
  useQuery,
  useQueryClient,
} from '@tanstack/react-query'
import type { Models } from '@appwrite.io/console'
import { sdk } from '@/lib/appwrite/sdk'
import { DEFAULT_STALE_TIME } from './constants'

const PASSKEYS_STALE_TIME = 30 * 1000

export function userPasskeysQueryKey(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return ['user', 'passkeys', 'project', projectId, userId] as const
}

export function userRecoveryCodesQueryKey(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return ['user', 'mfa-recovery-codes', 'project', projectId, userId] as const
}

/**
 * List the passkeys registered by a user.
 *
 * A user has a small bounded number of passkeys (the server caps it), so the
 * first page is the whole list; no paging state is needed here.
 */
export async function fetchUserPasskeys(
  projectId: string,
  userId: string,
): Promise<Models.PasskeyList> {
  const projectSdk = sdk.forProject(projectId)
  return await projectSdk.users.listPasskeys({ userId })
}

export function userPasskeysQueryOptions(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return queryOptions({
    queryKey: userPasskeysQueryKey(projectId, userId),
    queryFn: () => fetchUserPasskeys(projectId!, userId!),
    enabled: !!projectId && !!userId,
    staleTime: PASSKEYS_STALE_TIME,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    gcTime: projectId && userId ? 5 * 60 * 1000 : 0,
  })
}

export function useUserPasskeys(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return useQuery(userPasskeysQueryOptions(projectId, userId))
}

/**
 * Read a user's MFA recovery codes.
 *
 * `null` means the user has not generated codes yet; that is a normal state,
 * not an error, so the query resolves instead of retrying a 404.
 */
export async function fetchUserMFARecoveryCodes(
  projectId: string,
  userId: string,
): Promise<string[] | null> {
  const projectSdk = sdk.forProject(projectId)
  try {
    const response = await projectSdk.users.getMFARecoveryCodes({ userId })
    return response.recoveryCodes ?? []
  } catch (error) {
    if ((error as { code?: number }).code === 404) return null
    throw error
  }
}

export function userRecoveryCodesQueryOptions(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return queryOptions({
    queryKey: userRecoveryCodesQueryKey(projectId, userId),
    queryFn: () => fetchUserMFARecoveryCodes(projectId!, userId!),
    enabled: !!projectId && !!userId,
    staleTime: DEFAULT_STALE_TIME,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  })
}

export function useUserMFARecoveryCodes(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return useQuery(userRecoveryCodesQueryOptions(projectId, userId))
}

function invalidateUserSecurity(
  queryClient: ReturnType<typeof useQueryClient>,
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  return Promise.all([
    queryClient.invalidateQueries({
      queryKey: userPasskeysQueryKey(projectId, userId),
    }),
    queryClient.invalidateQueries({
      queryKey: userRecoveryCodesQueryKey(projectId, userId),
    }),
    queryClient.invalidateQueries({
      queryKey: ['user', 'mfa-factors', 'project', projectId, userId],
    }),
    queryClient.invalidateQueries({
      queryKey: ['user', 'project', projectId, userId],
    }),
  ])
}

export function useUpdateUserPasskey(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: ({ passkeyId, name }: { passkeyId: string; name: string }) => {
      if (!projectId || !userId) {
        throw new Error('Project ID and User ID are required')
      }
      return sdk.forProject(projectId).users.updatePasskey({
        userId,
        passkeyId,
        name,
      })
    },
    onSuccess: () =>
      queryClient.refetchQueries({
        queryKey: userPasskeysQueryKey(projectId, userId),
      }),
  })
}

export function useDeleteUserPasskey(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: (passkeyId: string) => {
      if (!projectId || !userId) {
        throw new Error('Project ID and User ID are required')
      }
      return sdk
        .forProject(projectId)
        .users.deletePasskey({ userId, passkeyId })
    },
    onSuccess: () =>
      queryClient.refetchQueries({
        queryKey: userPasskeysQueryKey(projectId, userId),
      }),
  })
}

/**
 * Generate the first set of recovery codes for a user.
 *
 * The Worker rejects this with 409 when codes already exist; the UI calls
 * this only when the read query returned `null`.
 */
export function useCreateUserMFARecoveryCodes(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: () => {
      if (!projectId || !userId) {
        throw new Error('Project ID and User ID are required')
      }
      return sdk.forProject(projectId).users.createMFARecoveryCodes({ userId })
    },
    onSuccess: () => invalidateUserSecurity(queryClient, projectId, userId),
  })
}

/**
 * Rotate a user's recovery codes. Every previously issued code stops working.
 */
export function useUpdateUserMFARecoveryCodes(
  projectId: string | null | undefined,
  userId: string | null | undefined,
) {
  const queryClient = useQueryClient()

  return useMutation({
    mutationFn: () => {
      if (!projectId || !userId) {
        throw new Error('Project ID and User ID are required')
      }
      return sdk.forProject(projectId).users.updateMFARecoveryCodes({ userId })
    },
    onSuccess: () => invalidateUserSecurity(queryClient, projectId, userId),
  })
}
