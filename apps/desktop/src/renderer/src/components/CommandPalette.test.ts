import { describe, expect, it } from 'vitest'
import {
  MANAGE_PALETTE_ENTRIES,
  filterAndRankPaletteItems,
  scorePaletteItem,
  type CommandPaletteItem
} from './CommandPalette'

const noop = (): void => {}

describe('CommandPalette search and ranking', () => {
  it('finds commands by keywords that do not appear in their titles', () => {
    const items: CommandPaletteItem[] = [
      { id: 'settings', category: 'manage', title: 'Configuration', keywords: ['kv cache'], onSelect: noop },
      { id: 'chat', category: 'actions', title: 'Open conversation', onSelect: noop }
    ]
    expect(filterAndRankPaletteItems(items, 'kv cache').map((entry) => entry.id)).toEqual(['settings'])
  })

  it.each(['appearance', 'accent', 'color', 'theme', 'ember'])(
    'finds accent appearance settings with the %s keyword',
    (query) => {
      const entry = MANAGE_PALETTE_ENTRIES.find((item) => item.section === 'customization')!
      const item: CommandPaletteItem = {
        id: `manage:${entry.section}`,
        category: 'manage',
        title: entry.title,
        subtitle: entry.subtitle,
        keywords: entry.keywords,
        onSelect: noop
      }
      expect(scorePaletteItem(item, query)).toBeGreaterThan(0)
    }
  )

  it('prefers exact and prefix title matches over distant substring or fuzzy matches', () => {
    const items: CommandPaletteItem[] = [
      {
        id: 'conv',
        category: 'conversations',
        title: 'Debugging unload behavior in scripts',
        onSelect: noop
      },
      {
        id: 'unload',
        category: 'actions',
        title: 'Unload model',
        subtitle: 'Free VRAM',
        onSelect: noop
      }
    ]
    const ranked = filterAndRankPaletteItems(items, 'unload')
    expect(ranked[0]?.id).toBe('unload')
  })

  it('requires every whitespace-separated query token to match', () => {
    const item: CommandPaletteItem = {
      id: 'model:qwen',
      category: 'models',
      title: 'Qwen3-VL-8B-Instruct',
      subtitle: 'Remote · Workstation',
      keywords: ['qwen', 'remote'],
      onSelect: noop
    }
    expect(scorePaletteItem(item, 'qwen workstation')).toBeGreaterThan(0)
    expect(scorePaletteItem(item, 'qwen whisper')).toBe(0)
  })

  it('supports compact subsequence fuzzy queries on titles', () => {
    const item: CommandPaletteItem = {
      id: 'action:incognito',
      category: 'actions',
      title: 'Toggle incognito chat',
      onSelect: noop
    }
    expect(scorePaletteItem(item, 'incog')).toBeGreaterThan(0)
    expect(scorePaletteItem(item, 'tglinc')).toBeGreaterThan(0)
  })
})
