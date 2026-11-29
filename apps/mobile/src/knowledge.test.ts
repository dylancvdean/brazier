import assert from 'node:assert/strict';
import test from 'node:test';
import type { DownloadJob, WikipediaArchive } from './api.ts';
import { groupWikipediaArchives, jobForArchive, selectWikipediaArchives } from './knowledge.ts';

function archive(patch: Partial<WikipediaArchive> & Pick<WikipediaArchive, 'id' | 'language' | 'variant'>): WikipediaArchive {
  return {
    language_name: patch.language, language_code: patch.language, variant_label: patch.variant, title: patch.id,
    summary: '', article_count: 10, size_bytes: 1000, filename: `${patch.id}.zim`, snapshot: '2026-01',
    in_catalog: true, installed: null, ...patch,
  };
}

test('an empty search keeps installed archives and the featured languages', () => {
  const ady = archive({ id: 'wikipedia_ady_all', language: 'ady', language_name: 'Adyghe', variant: 'all', installed: {
    bytes: 1, filename: 'wikipedia_ady_all_nopic_2026-11.zim', snapshot: '2026-11', sha256: 'abc', installed_at: 'now',
  } });
  const selected = selectWikipediaArchives([
    archive({ id: 'wikipedia_en_top', language: 'en', language_name: 'English', variant: 'top' }),
    archive({ id: 'wikipedia_en_all', language: 'en', language_name: 'English', variant: 'all' }),
    archive({ id: 'wikipedia_ja_all', language: 'ja', language_name: 'Japanese', variant: 'all' }),
    ady,
    archive({ id: 'wikipedia_ko_top', language: 'ko', language_name: 'Korean', variant: 'top' }),
  ], '');
  assert.deepEqual(selected.map(({ id }) => id), [
    'wikipedia_en_top', 'wikipedia_en_all', 'wikipedia_ja_all', 'wikipedia_ady_all', 'wikipedia_ko_top',
  ]);
  assert.deepEqual(groupWikipediaArchives(selected).map((group) => group.language), ['ady', 'en', 'ja', 'ko']);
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
