import type { DownloadJob, WikipediaArchive } from './api.ts';

const FEATURED_LANGUAGES = [
  'en', 'en-simple', 'es', 'fr', 'de', 'pt', 'ru', 'zh', 'ja', 'ar', 'hi', 'it', 'nl', 'pl', 'uk', 'sv', 'ko', 'vi',
  'id', 'tr', 'fa', 'he',
];

const ACTIVE = new Set(['pending', 'downloading', 'paused']);

export type WikipediaLanguageGroup = { language: string; languageName: string; archives: WikipediaArchive[] };

function variantOrder(variant: string): number {
  if (variant === 'top') return 0;
  if (variant === 'all') return 1;
  return 2;
}

/** Installed archives plus a short featured list, or every match for a search. */
export function selectWikipediaArchives(archives: readonly WikipediaArchive[], query: string): WikipediaArchive[] {
  const needle = query.trim().toLowerCase();
  if (!needle) {
    const featured = new Set(FEATURED_LANGUAGES);
    return archives.filter((archive) => archive.installed != null || featured.has(archive.language));
  }
  return archives.filter((archive) => [
    archive.language, archive.language_name, archive.language_code, archive.title, archive.summary, archive.variant_label,
  ].some((value) => value.toLowerCase().includes(needle)));
}

/** Group by the filename language code, with Top articles ahead of Complete. */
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
    left.languageName.localeCompare(right.languageName) || left.language.localeCompare(right.language));
}

export function articleCount(count: number): string | null {
  if (!Number.isFinite(count) || count <= 0) return null;
  return `${count.toLocaleString()} articles`;
}

/** The newest job for an archive, preferring one that is still running. */
export function jobForArchive(jobs: readonly DownloadJob[], archiveId: string): DownloadJob | null {
  const matches = jobs.filter((job) => job.kind === 'wikipedia' && job.repo_id === archiveId);
  return matches.find((job) => ACTIVE.has(job.status)) ?? matches[0] ?? null;
}

export function jobIsActive(job: DownloadJob | null): boolean {
  return job != null && ACTIVE.has(job.status);
}
