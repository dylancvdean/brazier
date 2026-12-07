/** How close to the end of a transcript still counts as reading its latest message. */
export const STICK_THRESHOLD = 96

export type ScrollMetrics = { scrollTop: number; scrollHeight: number; clientHeight: number }

/**
 * Whether a transcript keeps following new content after a scroll event.
 *
 * Reaching the end follows again. Only a move upward stops following: content
 * that grows below the viewport, or a scroll toward the end that has not
 * arrived yet, leaves the reader away from the end without having asked to be.
 */
export function nextStick(stuck: boolean, previousTop: number, metrics: ScrollMetrics): boolean {
  if (metrics.scrollHeight - metrics.scrollTop - metrics.clientHeight < STICK_THRESHOLD) return true
  if (metrics.scrollTop < previousTop) return false
  return stuck
}

export type BottomFollower = {
  /** Whether new content should be scrolled into view. */
  following: () => boolean
  /** Follow again: the reader sent a message or opened another transcript. */
  follow: () => void
  /** Records a scroll event of the transcript. */
  scrolled: (metrics: ScrollMetrics) => void
}

export function createBottomFollower(): BottomFollower {
  let stuck = true
  let top = 0
  return {
    following: () => stuck,
    follow: () => {
      stuck = true
    },
    scrolled: (metrics) => {
      stuck = nextStick(stuck, top, metrics)
      top = metrics.scrollTop
    }
  }
}
