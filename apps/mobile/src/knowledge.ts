import type { DownloadJob, KiwixLibrary, KiwixSource, KnowledgePack, WikipediaArchive } from './api.ts';

const ENGLISH = new Set(['en', 'en-simple']);

const ACTIVE = new Set(['pending', 'downloading', 'paused']);

export type WikipediaLanguageGroup = { language: string; languageName: string; archives: WikipediaArchive[] };

function englishRank(language: string): number {
  if (language === 'en') return 0;
  return ENGLISH.has(language) ? 1 : 2;
}

function variantOrder(variant: string): number {
  if (variant === 'top') return 0;
  if (variant === 'all') return 1;
  return 2;
}

/** English and installed archives, every language once asked for, or every match for a search. */
export function selectWikipediaArchives(
  archives: readonly WikipediaArchive[], query: string, otherLanguages = false,
): WikipediaArchive[] {
  const needle = query.trim().toLowerCase();
  if (!needle) {
    if (otherLanguages) return [...archives];
    return archives.filter((archive) => archive.installed != null || ENGLISH.has(archive.language));
  }
  return archives.filter((archive) => [
    archive.language, archive.language_name, archive.language_code, archive.title, archive.summary, archive.variant_label,
  ].some((value) => value.toLowerCase().includes(needle)));
}

/** Group by the filename language code, English first, with Top articles ahead of Complete. */
export function groupWikipediaArchives(archives: readonly WikipediaArchive[]): WikipediaLanguageGroup[] {
  const groups = new Map<string, WikipediaLanguageGroup>();
  for (const archive of archives) {
    const existing = groups.get(archive.language);
    if (existing) existing.archives.push(archive);
    else groups.set(archive.language, { language: archive.language, languageName: archive.language_name, archives: [archive] });
  }
  for (const group of groups.values()) {
    group.archives.sort((left, right) => variantOrder(left.variant) - variantOrder(right.variant));
  }
  return [...groups.values()].sort((left, right) =>
    englishRank(left.language) - englishRank(right.language) || left.languageName.localeCompare(right.languageName) || left.language.localeCompare(right.language));
}

export function articleCount(count: number): string | null {
  if (!Number.isFinite(count) || count <= 0) return null;
  return `${count.toLocaleString()} articles`;
}

/** The newest job for an archive, preferring one that is still running. */
export function jobForArchive(
  jobs: readonly DownloadJob[], archiveId: string, kind: 'wikipedia' | 'knowledge' = 'wikipedia',
): DownloadJob | null {
  const matches = jobs.filter((job) => job.kind === kind && job.repo_id === archiveId);
  return matches.find((job) => ACTIVE.has(job.status)) ?? matches[0] ?? null;
}

export function jobIsActive(job: DownloadJob | null): boolean {
  return job != null && ACTIVE.has(job.status);
}

export type KiwixCategoryGroup = { key: string; label: string; sources: KiwixSource[] };

export function kiwixSourceLabel(source: KiwixSource): string {
  const name = source.title || source.family_label;
  return source.language === 'en' ? name : `${name} · ${source.language_name}`;
}

/** English and installed sources, every language once asked for, or every match for a search. */
export function selectKiwixSources(sources: readonly KiwixSource[], query: string, otherLanguages = false): KiwixSource[] {
  const needle = query.trim().toLowerCase();
  if (!needle && otherLanguages) return [...sources];
  if (!needle) return sources.filter((source) => source.installed != null || source.language === 'en');
  return sources.filter((source) => [
    source.id, source.title, source.family_label, source.language, source.language_name, source.summary, source.category,
  ].some((value) => value.toLowerCase().includes(needle)));
}

/** One group per roadmap category, in the order the host lists them. */
export function groupKiwixSources(
  categories: KiwixLibrary['categories'], sources: readonly KiwixSource[],
): KiwixCategoryGroup[] {
  return categories.map((category) => ({
    key: category.key,
    label: category.label,
    sources: sources.filter((source) => source.category === category.key).sort((left, right) =>
      left.family_label.localeCompare(right.family_label)
      || Number(left.language !== 'en') - Number(right.language !== 'en')
      || kiwixSourceLabel(left).localeCompare(kiwixSourceLabel(right))),
  })).filter((group) => group.sources.length > 0);
}

export type PackCategoryGroup = { key: string; label: string; packs: KnowledgePack[] };

export function packLabel(pack: KnowledgePack): string {
  return pack.partition ? `${pack.title} · ${pack.partition}` : pack.title;
}

/** What a pack holds, its licence and who to credit. */
export function packDetail(pack: KnowledgePack): string {
  const count = (value: number, one: string, many: string) => (value > 0 ? `${value.toLocaleString()} ${value === 1 ? one : many}` : null);
  return [
    count(pack.documents, 'document', 'documents'), count(pack.tables, 'table', 'tables'),
    count(pack.entities, 'entity', 'entities'),
    pack.license ? `Licence: ${pack.license}` : null, pack.attribution ? `Source: ${pack.attribution}` : null,
  ].filter(Boolean).join(' · ');
}

/** Packs by category; partitions of one collection stay next to each other. */
export function groupPacks(packs: readonly KnowledgePack[], query: string): PackCategoryGroup[] {
  const needle = query.trim().toLowerCase();
  const groups = new Map<string, KnowledgePack[]>();
  for (const pack of packs) {
    if (needle && ![pack.id, pack.title, pack.summary, pack.category, pack.partition, pack.attribution]
      .some((value) => value.toLowerCase().includes(needle))) continue;
    const key = pack.category || 'other';
    groups.set(key, [...(groups.get(key) ?? []), pack]);
  }
  return [...groups.entries()].sort(([left], [right]) => left.localeCompare(right)).map(([key, members]) => {
    const words = key.replace(/[-_]+/g, ' ');
    return {
      key,
      label: words.charAt(0).toUpperCase() + words.slice(1),
      packs: members.sort((left, right) =>
        (left.group || left.id).localeCompare(right.group || right.id) || packLabel(left).localeCompare(packLabel(right))),
    };
  });
}

/** A pack in the shape an archive row draws; versions stand in for filenames. */
export function packArchiveItem(pack: KnowledgePack) {
  return {
    article_count: 0,
    size_bytes: pack.in_registry ? pack.download_bytes : pack.size_bytes,
    filename: pack.version,
    snapshot: pack.snapshot,
    in_catalog: pack.in_registry,
    installed: pack.installed
      ? { filename: pack.installed.version, snapshot: pack.installed.snapshot, bytes: pack.installed.bytes }
      : null,
  };
}
