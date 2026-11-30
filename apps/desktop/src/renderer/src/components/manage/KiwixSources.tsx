import { BookOpen, LoaderCircle, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  fetchKiwixLibrary,
  installKiwixSource,
  removeKiwixSource,
  type DownloadJob,
  type KiwixCategory,
  type KiwixLibrary,
  type KiwixSource
} from '../../api'
import { downloadJobsStore, useDownloadJobSettled } from '../../downloadJobsStore'
import { ArchiveCard } from './KnowledgeArchiveCard'

export type KiwixCategoryGroup = {
  key: string
  label: string
  sources: KiwixSource[]
}

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/** English and installed sources, every language once asked for, or every match for a search. */
export function selectKiwixSources(
  sources: readonly KiwixSource[],
  query: string,
  otherLanguages = false
): KiwixSource[] {
  const needle = query.trim().toLowerCase()
  if (!needle) {
    if (otherLanguages) return [...sources]
    return sources.filter((source) => source.installed != null || source.language === 'en')
  }
  return sources.filter((source) =>
    [
      source.id,
      source.title,
      source.family_label,
      source.language,
      source.language_name,
      source.summary,
      source.category
    ].some((value) => value.toLowerCase().includes(needle))
  )
}

/** One group per roadmap category, in the order the daemon lists them. */
export function groupKiwixSources(
  categories: readonly KiwixCategory[],
  sources: readonly KiwixSource[]
): KiwixCategoryGroup[] {
  return categories
    .map((category) => ({
      key: category.key,
      label: category.label,
      sources: sources
        .filter((source) => source.category === category.key)
        .sort(
          (left, right) =>
            left.family_label.localeCompare(right.family_label) ||
            Number(left.language !== 'en') - Number(right.language !== 'en') ||
            kiwixSourceLabel(left).localeCompare(kiwixSourceLabel(right))
        )
    }))
    .filter((group) => group.sources.length > 0)
}

export function kiwixSourceLabel(source: KiwixSource): string {
  const name = source.title || source.family_label
  return source.language === 'en' ? name : `${name} · ${source.language_name}`
}

type KiwixSourcesProps = {
  jobs: readonly DownloadJob[]
  busyId: string | null
  setBusyId: (id: string | null) => void
  onError: (message: string | null) => void
  onControl: (action: 'pause' | 'resume' | 'cancel', jobId: string) => void
}

/** Kiwix archives other than Wikipedia: dictionaries, Q&A sites, manuals, books. */
export function KiwixSources({
  jobs,
  busyId,
  setBusyId,
  onError,
  onControl
}: KiwixSourcesProps): React.JSX.Element {
  const [library, setLibrary] = useState<KiwixLibrary | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const [query, setQuery] = useState('')
  const [otherLanguages, setOtherLanguages] = useState(false)

  const load = useCallback(
    async (refresh: boolean) => {
      if (refresh) setRefreshing(true)
      try {
        setLibrary(await fetchKiwixLibrary(refresh))
      } catch (cause) {
        onError(errorText(cause))
      } finally {
        setRefreshing(false)
      }
    },
    [onError]
  )

  useEffect(() => {
    void load(false)
  }, [load])

  const reloadInstalled = useCallback(
    (job: DownloadJob) => {
      if (job.kind === 'knowledge') void load(false)
    },
    [load]
  )
  useDownloadJobSettled(reloadInstalled)

  const groups = useMemo(
    () =>
      groupKiwixSources(
        library?.categories ?? [],
        selectKiwixSources(library?.sources ?? [], query, otherLanguages)
      ),
    [library, query, otherLanguages]
  )

  async function run(id: string, action: () => Promise<unknown>): Promise<void> {
    setBusyId(id)
    onError(null)
    try {
      await action()
      await downloadJobsStore.refresh()
      await load(false)
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  return (
    <div className="settings-group">
      <div className="section-label">More sources</div>
      <p className="model-help">
        Dictionaries, travel guides, textbooks, Q&amp;A sites and manuals. The{' '}
        <code>knowledge_search</code> tool finds documents by the words in their titles and{' '}
        <code>knowledge_read</code> opens them with their links. Every result names its source,
        snapshot date and licence.
      </p>
      <div className="knowledge-toolbar">
        <input
          type="search"
          placeholder="Search sources and languages"
          aria-label="Search sources and languages"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
        <button
          type="button"
          className="secondary-action"
          aria-pressed={otherLanguages}
          onClick={() => setOtherLanguages((shown) => !shown)}
        >
          {otherLanguages ? 'Show English only' : 'Install other languages'}
        </button>
        <button
          type="button"
          className="secondary-action"
          disabled={refreshing}
          onClick={() => void load(true)}
        >
          {refreshing ? <LoaderCircle className="spin" size={14} /> : <RefreshCw size={14} />}
          Refresh catalog
        </button>
      </div>
      {library?.catalog_error && (
        <p className="settings-warning">
          The Kiwix catalog could not be refreshed ({library.catalog_error}). Installed sources
          are still available.
        </p>
      )}
      {!library ? (
        <div className="manage-placeholder">
          <LoaderCircle className="spin" size={16} />
          Loading sources…
        </div>
      ) : groups.length === 0 ? (
        <div className="manage-placeholder">
          <BookOpen size={16} />
          {query ? 'No sources match that search.' : 'No sources are listed yet.'}
        </div>
      ) : (
        groups.map((group) => (
          <div key={group.key}>
            <div className="section-label">{group.label}</div>
            <div className="knowledge-list">
              {group.sources.map((source) => (
                <ArchiveCard
                  key={source.id}
                  archive={source}
                  label={kiwixSourceLabel(source)}
                  jobKind="knowledge"
                  detail={source.license ? `Licence: ${source.license}` : null}
                  jobs={jobs}
                  busy={
                    busyId === source.id ||
                    jobs.some((job) => busyId === job.id && job.repo_id === source.id)
                  }
                  onInstall={() => void run(source.id, () => installKiwixSource(source.id))}
                  onRemove={() => void run(source.id, () => removeKiwixSource(source.id))}
                  onControl={onControl}
                />
              ))}
            </div>
          </div>
        ))
      )}
    </div>
  )
}
