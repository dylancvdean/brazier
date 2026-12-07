/**
 * Which host user a connection profile's local caches belong to. A saved
 * remote can be paired again as someone else under the same profile id, and
 * the cached chat list and Generate history must not follow it.
 */
const PROFILE_USER_KEY = 'brazier.profileUser.v1'

type Store = Pick<Storage, 'getItem' | 'setItem'>

/**
 * Record who the profile is now, and report whether private caches written
 * before must be dropped. A profile first seen as a member counts as changed:
 * anything cached earlier was the host owner's.
 */
export function profileUserChanged(
  profileId: string,
  user: { id: string; role: 'admin' | 'member' } | undefined,
  store: Store = localStorage
): boolean {
  const key = `${PROFILE_USER_KEY}.${encodeURIComponent(profileId)}`
  // The owner holds everything a host had before it had users.
  const current = user?.role === 'member' ? user.id : ''
  try {
    const previous = store.getItem(key)
    if (previous !== current) store.setItem(key, current)
    return previous === null ? current !== '' : previous !== current
  } catch {
    return false
  }
}
