import type { GenerateHistoryEntry } from './components/GenerateHistorySidebar'

const GENERATE_HISTORY_KEY = 'brazier.generateHistory.v1'

function storageKey(profileId: string): string {
  return `${GENERATE_HISTORY_KEY}.${encodeURIComponent(profileId)}`
}

export function readGenerateHistory(profileId: string): GenerateHistoryEntry[] {
  try {
    const value = localStorage.getItem(storageKey(profileId))
    const parsed = value ? (JSON.parse(value) as unknown) : []
    return Array.isArray(parsed) ? (parsed as GenerateHistoryEntry[]) : []
  } catch {
    return []
  }
}

export function writeGenerateHistory(profileId: string, entries: GenerateHistoryEntry[]): void {
  try {
    localStorage.setItem(storageKey(profileId), JSON.stringify(entries.slice(0, 100)))
  } catch {
    // Best-effort local history.
  }
}

/** Adds a result to the saved history of a profile that is not on screen. */
export function keepGenerated(profileId: string, entry: GenerateHistoryEntry): void {
  writeGenerateHistory(profileId, [entry, ...readGenerateHistory(profileId)])
}
