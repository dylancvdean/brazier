import { describe, expect, it } from 'vitest'
import type { WikipediaArchive } from '../../api'
import { groupWikipediaArchives, selectWikipediaArchives } from './KnowledgeSection'

function archive(overrides: Partial<WikipediaArchive> & Pick<WikipediaArchive, 'id' | 'language'>): WikipediaArchive {
  return {
    language_name: overrides.language_name ?? overrides.language,
    language_code: overrides.language_code ?? 'und',
    variant: overrides.variant ?? 'all',
    variant_label: overrides.variant_label ?? 'Complete',
    title: overrides.title ?? 'Wikipedia',
    summary: overrides.summary ?? '',
    article_count: overrides.article_count ?? 10,
    size_bytes: overrides.size_bytes ?? 100,
    filename: overrides.filename ?? `${overrides.id}_nopic_2026-06.zim`,
    snapshot: overrides.snapshot ?? '2026-06',
    in_catalog: overrides.in_catalog ?? true,
    installed: overrides.installed ?? null,
    ...overrides
  }
}

describe('Wikipedia archive list', () => {
  const archives = [
    archive({
      id: 'wikipedia_en_all',
      language: 'en',
      language_name: 'English',
      variant: 'all',
      variant_label: 'Complete'
    }),
    archive({
      id: 'wikipedia_en_top',
      language: 'en',
      language_name: 'English',
      variant: 'top',
      variant_label: 'Top articles'
    }),
    archive({
      id: 'wikipedia_ady_all',
      language: 'ady',
      language_name: 'Adyghe',
      summary: 'Адыгэбзэ'
    }),
    archive({
      id: 'wikipedia_de_top',
      language: 'de',
      language_name: 'German',
      variant: 'top',
      variant_label: 'Top articles',
      installed: {
        bytes: 10,
        filename: 'wikipedia_de_top_nopic_2026-01.zim',
        snapshot: '2026-01',
        sha256: 'aa',
        installed_at: 1
      }
    })
  ]

  it('shows English and installed archives before a search', () => {
    const visible = selectWikipediaArchives(archives, '')
    expect(visible.map((entry) => entry.id)).toEqual([
      'wikipedia_en_all',
      'wikipedia_en_top',
      'wikipedia_de_top'
    ])
  })

  it('lists every language, English first, once other languages are asked for', () => {
    const groups = groupWikipediaArchives(selectWikipediaArchives(archives, '', true))
    expect(groups.map((group) => group.language)).toEqual(['en', 'ady', 'de'])
  })

  it('searches names, codes, and native summaries', () => {
    expect(selectWikipediaArchives(archives, 'adyghe').map((entry) => entry.id)).toEqual([
      'wikipedia_ady_all'
    ])
    expect(selectWikipediaArchives(archives, 'адыгэ').map((entry) => entry.id)).toEqual([
      'wikipedia_ady_all'
    ])
  })

  it('groups a language and lists top articles before the complete dump', () => {
    const groups = groupWikipediaArchives(selectWikipediaArchives(archives, 'english'))
    expect(groups).toHaveLength(1)
    expect(groups[0]?.language).toBe('en')
    expect(groups[0]?.archives.map((entry) => entry.variant)).toEqual(['top', 'all'])
  })
})
