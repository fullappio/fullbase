/**
 * React Query hooks for ephemeral API keys.
 *
 * Project endpoint: `POST /v1/project/keys/ephemeral` through the project SDK.
 * Organization endpoint: `POST /v1/organization/projects/:projectId/keys/ephemeral`.
 * Both return the secret once; ephemeral keys are never listed by the key list.
 */

import { useMutation } from '@tanstack/react-query'
import type { Models, ProjectKeyScopes } from '@appwrite.io/console'
import { sdk } from '@/lib/appwrite/sdk'

export const EPHEMERAL_KEY_MIN_DURATION = 1
export const EPHEMERAL_KEY_MAX_DURATION = 3_600

export type CreateEphemeralKeyInput = {
  scopes: string[]
  /** Seconds before the key expires. The Worker accepts 1 to 3,600. */
  duration: number
}

export type EphemeralKeyResult = {
  keyId: string
  secret: string
  expire: string
  scopes: string[]
}

function toResult(key: Models.EphemeralKey): EphemeralKeyResult {
  if (!key.secret?.trim()) {
    throw new Error('Failed to create ephemeral API key: empty secret')
  }

  return {
    keyId: key.$id,
    secret: key.secret,
    expire: key.expire,
    scopes: key.scopes,
  }
}

function validInput(input: CreateEphemeralKeyInput) {
  if (input.scopes.length === 0) {
    throw new Error('Select at least one scope for the ephemeral key.')
  }
  if (
    !Number.isInteger(input.duration) ||
    input.duration < EPHEMERAL_KEY_MIN_DURATION ||
    input.duration > EPHEMERAL_KEY_MAX_DURATION
  ) {
    throw new Error('Duration must be between 1 and 3,600 seconds.')
  }
}

export function useCreateEphemeralKey(
  projectId: string | null | undefined,
) {
  return useMutation({
    mutationFn: async (
      input: CreateEphemeralKeyInput,
    ): Promise<EphemeralKeyResult> => {
      if (!projectId) {
        throw new Error('Project ID is required')
      }
      validInput(input)

      const key = await sdk.forProject(projectId).project.createEphemeralKey({
        scopes: input.scopes as ProjectKeyScopes[],
        duration: input.duration,
      })

      return toResult(key)
    },
  })
}

export function useCreateOrganizationEphemeralKey(
  organizationId: string | null | undefined,
) {
  return useMutation({
    mutationFn: async ({
      projectId,
      ...input
    }: CreateEphemeralKeyInput & {
      projectId: string
    }): Promise<EphemeralKeyResult> => {
      if (!organizationId) {
        throw new Error('Organization ID is required')
      }
      if (!projectId) {
        throw new Error('Project ID is required')
      }
      validInput(input)

      const key = await sdk.forConsole
        .organization(organizationId)
        .createEphemeralProjectKey({
          projectId,
          scopes: input.scopes as ProjectKeyScopes[],
          duration: input.duration,
        })

      return toResult(key)
    },
  })
}