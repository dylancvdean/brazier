import { describe, expect, it } from 'vitest'
import { profileUserChanged } from './profileUser'

function store(): Pick<Storage, 'getItem' | 'setItem'> {
  const values = new Map<string, string>()
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => void values.set(key, value)
  }
}

const owner = { id: 'admin', role: 'admin' as const }
const maya = { id: 'u1', role: 'member' as const }

describe('profile user', () => {
  it('keeps caches for a host without users and for the owner', () => {
    const s = store()
    expect(profileUserChanged('local', undefined, s)).toBe(false)
    expect(profileUserChanged('local', undefined, s)).toBe(false)
    expect(profileUserChanged('r1', owner, s)).toBe(false)
    expect(profileUserChanged('r1', owner, s)).toBe(false)
  })

  it('drops caches when the same profile becomes another user', () => {
    const s = store()
    profileUserChanged('r1', owner, s)
    expect(profileUserChanged('r1', maya, s)).toBe(true)
    expect(profileUserChanged('r1', maya, s)).toBe(false)
    expect(profileUserChanged('r1', owner, s)).toBe(true)
    expect(profileUserChanged('r2', owner, s)).toBe(false)
  })

  it('treats a profile first seen as a member as changed', () => {
    expect(profileUserChanged('r1', maya, store())).toBe(true)
  })

  it('keeps the owner’s caches when a host gains users', () => {
    const s = store()
    profileUserChanged('local', undefined, s)
    expect(profileUserChanged('local', owner, s)).toBe(false)
  })
})
