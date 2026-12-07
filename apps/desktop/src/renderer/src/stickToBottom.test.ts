import { describe, expect, it } from 'vitest'
import { createBottomFollower } from './stickToBottom'

describe('following the end of a transcript', () => {
  it('keeps following while content grows faster than the scroll catches up', () => {
    const follower = createBottomFollower()
    follower.scrolled({ scrollTop: 400, scrollHeight: 1000, clientHeight: 600 })
    // A long chunk arrived mid-scroll: the view is far from the end but never moved up.
    follower.scrolled({ scrollTop: 450, scrollHeight: 2000, clientHeight: 600 })
    expect(follower.following()).toBe(true)
  })

  it('stops when the reader scrolls up and resumes at the end', () => {
    const follower = createBottomFollower()
    follower.scrolled({ scrollTop: 1400, scrollHeight: 2000, clientHeight: 600 })
    follower.scrolled({ scrollTop: 900, scrollHeight: 2000, clientHeight: 600 })
    expect(follower.following()).toBe(false)
    // Scrolling down without reaching the end is still reading earlier messages.
    follower.scrolled({ scrollTop: 1000, scrollHeight: 2400, clientHeight: 600 })
    expect(follower.following()).toBe(false)
    follower.scrolled({ scrollTop: 1750, scrollHeight: 2400, clientHeight: 600 })
    expect(follower.following()).toBe(true)
  })

  it('follows again when asked, and stays at the end when content shrinks', () => {
    const follower = createBottomFollower()
    follower.scrolled({ scrollTop: 1400, scrollHeight: 2000, clientHeight: 600 })
    follower.scrolled({ scrollTop: 200, scrollHeight: 2000, clientHeight: 600 })
    follower.follow()
    expect(follower.following()).toBe(true)
    // The live reply was replaced by a shorter saved one; the view was clamped upward.
    follower.scrolled({ scrollTop: 1400, scrollHeight: 2000, clientHeight: 600 })
    follower.scrolled({ scrollTop: 1100, scrollHeight: 1700, clientHeight: 600 })
    expect(follower.following()).toBe(true)
  })
})
