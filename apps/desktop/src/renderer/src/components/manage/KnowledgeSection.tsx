import { BookOpen, LoaderCircle, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  cancelDownloadJob,
  fetchWikipediaLibrary,
  installWikipediaArchive,
  pauseDownloadJob,
  removeWikipediaArchive,
  resumeDownloadJob,
  type DownloadJob,
  type WikipediaArchive,
  type WikipediaLibrary
} from '../../api'
import { useConnectionProfile } from '../../connectionProfile'
import { ArchiveCard } from './KnowledgeArchiveCard'
import { KiwixSources } from './KiwixSources'
import { PackSources } from './PackSources'
import { downloadJobsStore, useDownloadJobSettled, useDownloadJobs } from '../../downloadJobsStore'

const ENGLISH = new Set(['en', 'en-simple'])

export type WikipediaLanguageGroup = {
  language: string
  languageName: string
  archives: WikipediaArchive[]
}

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

function englishRank(language: string): number {
  if (language === 'en') return 0
  return ENGLISH.has(language) ? 1 : 2
}

function variantOrder(variant: string): number {
  if (variant === 'top') return 0
  if (variant === 'all') return 1
  return 2
}

/** English and installed archives, every language once asked for, or every match for a search. */
export function selectWikipediaArchives(
  archives: readonly WikipediaArchive[],
  query: string,
  otherLanguages = false
): WikipediaArchive[] {
  const needle = query.trim().toLowerCase()
  if (!needle) {
    if (otherLanguages) return [...archives]
    return archives.filter((archive) => archive.installed != null || ENGLISH.has(archive.language))
  }
  return archives.filter((archive) =>
    [
      archive.language,
      archive.language_name,
      archive.language_code,
      archive.title,
      archive.summary,
      archive.variant_label
    ].some((value) => value.toLowerCase().includes(needle))
  )
}

/** Group by the filename language code, English first, with Top articles ahead of Complete. */
export function groupWikipediaArchives(
  archives: readonly WikipediaArchive[]
): WikipediaLanguageGroup[] {
  const groups = new Map<string, WikipediaLanguageGroup>()
  for (const archive of archives) {
    const existing = groups.get(archive.language)
    if (existing) {
      existing.archives.push(archive)
    } else {
      groups.set(archive.language, {
        language: archive.language,
        languageName: archive.language_name,
        archives: [archive]
      })
    }
  }
  for (const group of groups.values()) {
    group.archives.sort((left, right) => variantOrder(left.variant) - variantOrder(right.variant))
  }
  return [...groups.values()].sort(
    (left, right) =>
      englishRank(left.language) - englishRank(right.language) ||
      left.languageName.localeCompare(right.languageName) ||
      left.language.localeCompare(right.language)
  )
}

type KnowledgeSectionProps = {
  onError: (message: string | null) => void
}

export function KnowledgeSection({ onError }: KnowledgeSectionProps): React.JSX.Element {
  const connectionProfile = useConnectionProfile()
  const { jobs } = useDownloadJobs(connectionProfile.id)
  const [library, setLibrary] = useState<WikipediaLibrary | null>(null)
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [query, setQuery] = useState('')
  const [otherLanguages, setOtherLanguages] = useState(false)
  const [busyId, setBusyId] = useState<string | null>(null)

  const load = useCallback(
    async (refresh: boolean) => {
      if (refresh) setRefreshing(true)
      onError(null)
      try {
        setLibrary(await fetchWikipediaLibrary(refresh))
      } catch (cause) {
        onError(errorText(cause))
      } finally {
        setLoading(false)
        setRefreshing(false)
      }
    },
    [onError]
  )

  useEffect(() => {
    void load(false)
  }, [load])

  const reloadInstalled = useCallback((job: DownloadJob) => {
    if (job.kind === 'wikipedia') void load(false)
  }, [load])
  useDownloadJobSettled(reloadInstalled)

  const groups = useMemo(
    () => groupWikipediaArchives(selectWikipediaArchives(library?.archives ?? [], query, otherLanguages)),
    [library, query, otherLanguages]
  )

  async function install(id: string): Promise<void> {
    setBusyId(id)
    onError(null)
    try {
      await installWikipediaArchive(id)
      await downloadJobsStore.refresh()
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  async function remove(id: string): Promise<void> {
    setBusyId(id)
    onError(null)
    try {
      await removeWikipediaArchive(id)
      await load(false)
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  async function control(action: 'pause' | 'resume' | 'cancel', jobId: string): Promise<void> {
    setBusyId(jobId)
    onError(null)
    try {
      if (action === 'pause') await pauseDownloadJob(jobId)
      else if (action === 'resume') await resumeDownloadJob(jobId)
      else await cancelDownloadJob(jobId)
      await downloadJobsStore.refresh()
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  if (loading && !library) {
    return (
      <section>
        <header className="manage-heading">
          <h2>Knowledge bases</h2>
        </header>
        <div className="manage-placeholder">
          <LoaderCircle className="spin" size={16} />
          Loading Wikipedia archives…
        </div>
      </section>
    )
  }

  return (
    <section>
      <header className="manage-heading">
        <h2>Knowledge bases</h2>
        <p>
          Offline reference material for chat and the agent. Brazier downloads the official Kiwix
          archives and keeps them on this machine; nothing is looked up online.
        </p>
      </header>
      <div className="settings-group">
        <div className="section-label">Wikipedia</div>
        <p className="model-help">
          The <code>wikipedia</code> tool looks up an article by title in whatever you install
          here. Picture editions and topic slices are not offered.
        </p>
        <div className="knowledge-toolbar">
          <input
            type="search"
            placeholder="Search languages"
            aria-label="Search languages"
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
            The Wikipedia catalog could not be refreshed ({library.catalog_error}). Installed
            archives are still available.
          </p>
        )}
        {groups.length === 0 ? (
          <div className="manage-placeholder">
            <BookOpen size={16} />
            {query ? 'No archives match that search.' : 'No Wikipedia archives are listed yet.'}
          </div>
        ) : (
          groups.map((group) => (
            <div key={group.language}>
              <div className="section-label">
                {group.languageName} · {group.language}
              </div>
              <div className="knowledge-list">
                {group.archives.map((archive) => (
                  <ArchiveCard
                    key={archive.id}
                    archive={archive}
                    label={archive.variant_label}
                    jobKind="wikipedia"
                    jobs={jobs}
                    busy={busyId === archive.id || jobs.some((job) => busyId === job.id && job.repo_id === archive.id)}
                    onInstall={() => void install(archive.id)}
                    onRemove={() => void remove(archive.id)}
                    onControl={(action, jobId) => void control(action, jobId)}
                  />
                ))}
              </div>
            </div>
          ))
        )}
      </div>
      <KiwixSources
        jobs={jobs}
        busyId={busyId}
        setBusyId={setBusyId}
        onError={onError}
        onControl={(action, jobId) => void control(action, jobId)}
      />
      <PackSources
        jobs={jobs}
        busyId={busyId}
        setBusyId={setBusyId}
        onError={onError}
        onControl={(action, jobId) => void control(action, jobId)}
      />
    </section>
  )
}
