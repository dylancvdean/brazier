import { describe, expect, it } from 'vitest'
import type { KnowledgePack } from '../../api'
import { groupPacks, packCardItem, packCategoryLabel, packDetail, packLabel } from './PackSources'

function pack(overrides: Partial<KnowledgePack>): KnowledgePack {
  return {
    id: 'geonames',
    version: '2026.10',
    title: 'GeoNames',
    summary: 'Places and populations',
    category: 'geography',
    group: '',
    partition_kind: '',
    partition: '',
    language: 'en',
    snapshot: '2026-10-01',
    license: 'CC BY 4.0',
    license_url: '',
    attribution: 'GeoNames',
    homepage: '',
    documents: 0,
    tables: 2,
    entities: 1,
    download_bytes: 1000,
    size_bytes: 4000,
    in_registry: true,
    installed: null,
    ...overrides
  }
}

describe('knowledge packs', () => {
  it('groups by category and keeps partitions of a collection together', () => {
    const packs = [
      pack({ id: 'caselaw-9th', title: 'Case law', category: 'federal-law', group: 'caselaw', partition: '9th Circuit' }),
      pack({ id: 'usc', title: 'US Code', category: 'federal-law' }),
      pack({ id: 'caselaw-2nd', title: 'Case law', category: 'federal-law', group: 'caselaw', partition: '2nd Circuit' }),
      pack({})
    ]
    const groups = groupPacks(packs, '')
    expect(groups.map((group) => group.label)).toEqual(['Federal law', 'Geography'])
    expect(groups[0].packs.map(packLabel)).toEqual([
      'Case law · 2nd Circuit',
      'Case law · 9th Circuit',
      'US Code'
    ])
    expect(groupPacks(packs, '9th').flatMap((group) => group.packs.map((item) => item.id))).toEqual([
      'caselaw-9th'
    ])
    expect(packCategoryLabel('')).toBe('Other')
  })

  it('describes contents, licence and source', () => {
    expect(packDetail(pack({}))).toBe('2 tables · 1 entity · Licence: CC BY 4.0 · Source: GeoNames')
    expect(packDetail(pack({ documents: 1200, tables: 0, entities: 2, attribution: '' }))).toBe(
      `${(1200).toLocaleString()} documents · 2 entities · Licence: CC BY 4.0`
    )
  })

  it('offers an update when the registry has a newer version than the installed one', () => {
    const installed = { version: '2026.07', snapshot: '2026-07-01', bytes: 4000, installed_at: 1 }
    const item = packCardItem(pack({ installed }))
    expect(item.installed?.filename).not.toBe(item.filename)
    expect(item.size_bytes).toBe(1000)
    const local = packCardItem(pack({ in_registry: false, download_bytes: 0, installed }))
    expect(local.in_catalog).toBe(false)
    expect(local.size_bytes).toBe(4000)
  })
})
