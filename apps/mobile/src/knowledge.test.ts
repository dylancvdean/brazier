import assert from 'node:assert/strict';
import test from 'node:test';
import type { DownloadJob, KiwixSource, KnowledgePack, WikipediaArchive } from './api.ts';
import {
  groupKiwixSources, groupPacks, groupWikipediaArchives, packArchiveItem, packDetail, packLabel, jobForArchive, kiwixSourceLabel, selectKiwixSources, selectWikipediaArchives,
} from './knowledge.ts';

function archive(patch: Partial<WikipediaArchive> & Pick<WikipediaArchive, 'id' | 'language' | 'variant'>): WikipediaArchive {
  return {
    language_name: patch.language, language_code: patch.language, variant_label: patch.variant, title: patch.id,
    summary: '', article_count: 10, size_bytes: 1000, filename: `${patch.id}.zim`, snapshot: '2026-01',
    in_catalog: true, installed: null, ...patch,
  };
}

test('an empty search keeps English and installed archives until other languages are asked for', () => {
  const ady = archive({ id: 'wikipedia_ady_all', language: 'ady', language_name: 'Adyghe', variant: 'all', installed: {
    bytes: 1, filename: 'wikipedia_ady_all_nopic_2026-11.zim', snapshot: '2026-11', sha256: 'abc', installed_at: 'now',
  } });
  const all = [
    archive({ id: 'wikipedia_en_top', language: 'en', language_name: 'English', variant: 'top' }),
    archive({ id: 'wikipedia_en_all', language: 'en', language_name: 'English', variant: 'all' }),
    archive({ id: 'wikipedia_ja_all', language: 'ja', language_name: 'Japanese', variant: 'all' }),
    ady,
    archive({ id: 'wikipedia_ko_top', language: 'ko', language_name: 'Korean', variant: 'top' }),
  ];
  const selected = selectWikipediaArchives(all, '');
  assert.deepEqual(selected.map(({ id }) => id), ['wikipedia_en_top', 'wikipedia_en_all', 'wikipedia_ady_all']);
  assert.deepEqual(groupWikipediaArchives(selected).map((group) => group.language), ['en', 'ady']);
  assert.deepEqual(groupWikipediaArchives(selectWikipediaArchives(all, '', true)).map((group) => group.language),
    ['en', 'ady', 'ja', 'ko']);
  assert.deepEqual(groupWikipediaArchives(selected).find((group) => group.language === 'en')?.archives.map(({ variant }) => variant),
    ['top', 'all']);
});

test('search matches a native-language summary and a language code', () => {
  const archives = [
    archive({ id: 'wikipedia_ady_all', language: 'ady', language_name: 'Adyghe', variant: 'all', summary: 'адыгэ Википеди' }),
    archive({ id: 'wikipedia_de_top', language: 'de', language_name: 'German', variant: 'top' }),
  ];
  assert.deepEqual(selectWikipediaArchives(archives, 'адыгэ').map(({ id }) => id), ['wikipedia_ady_all']);
  assert.deepEqual(selectWikipediaArchives(archives, 'de').map(({ id }) => id), ['wikipedia_de_top']);
  assert.deepEqual(selectWikipediaArchives(archives, 'zzz'), []);
});

test('an active download is preferred over an older completed job for the same archive', () => {
  const job = (status: string, id: string): DownloadJob => ({
    id, kind: 'wikipedia', repo_id: 'wikipedia_en_top', filename: 'wikipedia_en_top_nopic_2026-09.zim', status,
    bytes_downloaded: 10, total_bytes: 100, error: null, label: 'Wikipedia · English · Top articles',
  });
  const jobs = [job('completed', 'old'), job('downloading', 'live'), { ...job('pending', 'other'), repo_id: 'wikipedia_fr_all' }];
  assert.equal(jobForArchive(jobs, 'wikipedia_en_top')?.id, 'live');
  assert.equal(jobForArchive(jobs, 'wikipedia_fr_all')?.id, 'other');
  assert.equal(jobForArchive(jobs, 'wikipedia_ja_all'), null);
});

test('Kiwix sources show English and installed ones, grouped by category in host order', () => {
  const source = (id: string, overrides: Partial<KiwixSource> = {}): KiwixSource => ({
    id, family: 'wiktionary', family_label: 'Wiktionary', category: 'general', language: 'en', language_name: 'English',
    title: '', summary: '', article_count: 1, size_bytes: 1, filename: `${id}_2026-10.zim`, snapshot: '2026-10',
    license: 'CC BY-SA 4.0', in_catalog: true, installed: null, ...overrides,
  });
  const sources = [
    source('wiktionary_en_all'),
    source('wiktionary_fr_all', { language: 'fr', language_name: 'French' }),
    source('law.stackexchange.com_en_all', { family: 'stackexchange', family_label: 'Stack Exchange', category: 'legal', title: 'Law Stack Exchange' }),
  ];
  const categories = [{ key: 'general', label: 'General' }, { key: 'technical', label: 'Technical' }, { key: 'legal', label: 'Legal' }];
  assert.deepEqual(selectKiwixSources(sources, '').map(({ id }) => id), ['wiktionary_en_all', 'law.stackexchange.com_en_all']);
  assert.equal(selectKiwixSources(sources, '', true).length, sources.length);
  assert.deepEqual(selectKiwixSources(sources, 'french').map(({ id }) => id), ['wiktionary_fr_all']);
  assert.deepEqual(groupKiwixSources(categories, sources).map((group) => [group.label, group.sources.length]), [['General', 2], ['Legal', 1]]);
  assert.equal(kiwixSourceLabel(sources[1]!), 'Wiktionary · French');
  assert.equal(kiwixSourceLabel(sources[2]!), 'Law Stack Exchange');
  const job: DownloadJob = {
    id: 'j', kind: 'knowledge', repo_id: 'wiktionary_en_all', filename: 'a.zim', status: 'downloading',
    bytes_downloaded: 1, total_bytes: 2, error: null, label: null,
  };
  assert.equal(jobForArchive([job], 'wiktionary_en_all'), null);
  assert.equal(jobForArchive([job], 'wiktionary_en_all', 'knowledge')?.id, 'j');
});

test('knowledge packs group by category, keep partitions together and flag newer versions', () => {
  const pack = (id: string, overrides: Partial<KnowledgePack> = {}): KnowledgePack => ({
    id, version: '2026.10', title: id, summary: '', category: 'geography', group: '', partition: '', snapshot: '2026-10-01',
    license: 'CC BY 4.0', attribution: 'GeoNames', documents: 0, tables: 2, entities: 1, download_bytes: 1000,
    size_bytes: 4000, in_registry: true, installed: null, ...overrides,
  });
  const packs = [
    pack('caselaw-9th', { title: 'Case law', category: 'federal-law', group: 'caselaw', partition: '9th Circuit' }),
    pack('usc', { title: 'US Code', category: 'federal-law' }),
    pack('caselaw-2nd', { title: 'Case law', category: 'federal-law', group: 'caselaw', partition: '2nd Circuit' }),
    pack('geonames', { installed: { version: '2026.07', snapshot: '2026-07-01', bytes: 4000 } }),
  ];
  const groups = groupPacks(packs, '');
  assert.deepEqual(groups.map((group) => group.label), ['Federal law', 'Geography']);
  assert.deepEqual(groups[0]!.packs.map(packLabel), ['Case law · 2nd Circuit', 'Case law · 9th Circuit', 'US Code']);
  assert.deepEqual(groupPacks(packs, '9th').flatMap((group) => group.packs.map(({ id }) => id)), ['caselaw-9th']);
  assert.equal(packDetail(packs[3]!), '2 tables · 1 entity · Licence: CC BY 4.0 · Source: GeoNames');
  const item = packArchiveItem(packs[3]!);
  assert.notEqual(item.installed?.filename, item.filename);
  assert.equal(packArchiveItem(pack('local', { in_registry: false })).size_bytes, 4000);
});
