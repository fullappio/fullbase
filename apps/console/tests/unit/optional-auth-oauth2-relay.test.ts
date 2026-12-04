import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import {
  shouldRedirectGuestToSignIn,
  shouldRedirectToConsoleMfa,
} from '@/components/global/auth/RequireAuth'

// The redirect rules read the active Console profile, which looks at
// `localStorage` whenever `window` exists. Bun runs every test file in one
// process, and an earlier file can leave a `window` without `localStorage`.
// Run these checks as the server does, without `window`, and put it back.
const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window')

beforeAll(() => {
  Reflect.deleteProperty(globalThis, 'window')
})

afterAll(() => {
  if (previousWindow)
    Object.defineProperty(globalThis, 'window', previousWindow)
})

describe('native OAuth2 relay auth redirects', () => {
  test('keeps the success and failure relays on the page for guests', () => {
    expect(shouldRedirectGuestToSignIn('/auth/oauth2/success')).toBe(false)
    expect(shouldRedirectGuestToSignIn('/auth/oauth2/failure')).toBe(false)
  })

  test('keeps the success and failure relays on the page when MFA is required', () => {
    expect(shouldRedirectToConsoleMfa('/auth/oauth2/success')).toBe(false)
    expect(shouldRedirectToConsoleMfa('/auth/oauth2/failure')).toBe(false)
  })

  test('still sends protected console routes to sign-in or MFA', () => {
    expect(shouldRedirectGuestToSignIn('/projects/abc')).toBe(true)
    expect(shouldRedirectToConsoleMfa('/projects/abc')).toBe(true)
  })

  test('still sends the sign-in page to MFA when a challenge is required', () => {
    expect(shouldRedirectGuestToSignIn('/sign-in')).toBe(false)
    expect(shouldRedirectToConsoleMfa('/sign-in')).toBe(true)
  })
})

describe('transfer link auth redirects', () => {
  test('keeps a guest on the transfer page so it can offer sign-up', () => {
    expect(shouldRedirectGuestToSignIn('/transfer')).toBe(false)
  })

  test('still sends the transfer page to MFA mid sign-in', () => {
    expect(shouldRedirectToConsoleMfa('/transfer')).toBe(true)
  })
})
