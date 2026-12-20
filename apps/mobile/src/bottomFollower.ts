/** How close to the end of a transcript still counts as reading its latest message. */
export const STICK_THRESHOLD = 96;

export type ScrollMetrics = { top: number; contentHeight: number; viewHeight: number };

/**
 * Tracks whether a transcript should keep scrolling to its end as content arrives.
 * Reaching the end follows again; only a move upward stops following, so content
 * that grows below the view does not count as the reader leaving.
 */
export function createBottomFollower() {
  let stuck = true;
  let previous = 0;
  return {
    following: () => stuck,
    /** The reader sent a message or opened another transcript. */
    follow: () => { stuck = true; previous = 0; },
    scrolled: ({ top, contentHeight, viewHeight }: ScrollMetrics) => {
      if (contentHeight - top - viewHeight < STICK_THRESHOLD) stuck = true;
      else if (top < previous) stuck = false;
      previous = top;
    },
  };
}
