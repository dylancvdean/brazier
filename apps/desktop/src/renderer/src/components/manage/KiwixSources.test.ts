import { describe, expect, it } from 'vitest'
import type { KiwixSource } from '../../api'
import { groupKiwixSources, kiwixSourceLabel, selectKiwixSources } from './KiwixSources'

function source(overrides: Partial<KiwixSource> & Pick<KiwixSource, 'id'>): KiwixSource {
  return {
    family: 'wiktionary',
    family_label: 'Wiktionary',
    category: 'general',
    language: 'en',
    language_name: 'English',
    flavour: 'nopic',
    title: '',
    summary: '',
    article_count: 10,
    size_bytes: 100,
    filename: `${overrides.id}_2026-10.zim`,
    snapshot: '2026-10',
    license: 'CC BY-SA 4.0',
    license_url: '',
    in_catalog: true,
    installed: null,
    ...overrides
  }
}

const categories = [
  { key: 'general', label: 'General' },
  { key: 'technical', label: 'Technical' },
  { key: 'legal', label: 'Legal' }
]

const sources = [
  source({ id: 'wiktionary_en_all' }),
  source({ id: 'wiktionary_fr_all', language: 'fr', language_name: 'French' }),
  source({
    id: 'wikivoyage_de_all',
    family: 'wikivoyage',
    family_label: 'Wikivoyage',
    language: 'de',
    language_name: 'German',
    installed: { bytes: 1, filename: 'a.zim', snapshot: '2026-09', sha256: '', installed_at: 1, indexed: true }
  }),
  source({
    id: 'law.stackexchange.com_en_all',
    family: 'stackexchange',
    family_label: 'Stack Exchange',
    category: 'legal',
    title: 'Law Stack Exchange'
  })
]

describe('Kiwix source list', () => {
  it('shows English and installed sources until a search asks for more', () => {
    expect(selectKiwixSources(sources, '').map((item) => item.id)).toEqual([
      'wiktionary_en_all',
      'wikivoyage_de_all',
      'law.stackexchange.com_en_all'
    ])
    expect(selectKiwixSources(sources, 'french').map((item) => item.id)).toEqual([
      'wiktionary_fr_all'
    ])
    expect(selectKiwixSources(sources, 'legal').map((item) => item.id)).toEqual([
      'law.stackexchange.com_en_all'
    ])
  })

  it('groups by category in the daemon order and drops empty ones', () => {
    const groups = groupKiwixSources(categories, sources)
    expect(groups.map((group) => group.label)).toEqual(['General', 'Legal'])
    expect(groups[0].sources.map((item) => item.id)).toEqual([
      'wikivoyage_de_all',
      'wiktionary_en_all',
      'wiktionary_fr_all'
    ])
  })

  it('names a source by its title and adds the language when it is not English', () => {
    expect(kiwixSourceLabel(sources[3])).toBe('Law Stack Exchange')
    expect(kiwixSourceLabel(sources[1])).toBe('Wiktionary · French')
  })
})
