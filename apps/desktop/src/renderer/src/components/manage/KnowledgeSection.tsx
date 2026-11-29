import { BookOpen, Download, LoaderCircle, Pause, Play, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  cancelDownloadJob,
  fetchWikipediaLibrary,
  formatBytes,
  installWikipediaArchive,
  pauseDownloadJob,
  removeWikipediaArchive,
  resumeDownloadJob,
  type DownloadJob,
  type WikipediaArchive,
  type WikipediaLibrary
} from '../../api'
import { useConnectionProfile } from '../../connectionProfile'
import { downloadJobsStore, useDownloadJobSettled, useDownloadJobs } from '../../downloadJobsStore'

const FEATURED_LANGUAGES = [
  'en',
  'en-simple',
  'es',
  'fr',
  'de',
  'pt',
  'ru',
  'zh',
  'ja',
  'ar',
  'hi',
  'it',
  'nl',
  'pl',
  'uk',
  'sv',
  'ko',
  'vi',
  'id',
  'tr',
  'fa',
  'he'
]

const ACTIVE_JOB = new Set(['pending', 'downloading', 'paused'])

export type WikipediaLanguageGroup = {
  language: string
  languageName: string
  archives: WikipediaArchive[]
}

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

function variantOrder(variant: string): number {
  if (variant === 'top') return 0
  if (variant === 'all') return 1
  return 2
}

/** Installed archives plus a short featured list, or every match for a search. */
export function selectWikipediaArchives(
  archives: readonly WikipediaArchive[],
  query: string
): WikipediaArchive[] {
  const needle = query.trim().toLowerCase()
  if (!needle) {
    const featured = new Set(FEATURED_LANGUAGES)
    return archives.filter((archive) => archive.installed != null || featured.has(archive.language))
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

/** Group by the filename language code, with Top articles ahead of Complete. */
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
      left.languageName.localeCompare(right.languageName) ||
      left.language.localeCompare(right.language)
  )
}

function articleCount(count: number): string | null {
  if (!Number.isFinite(count) || count <= 0) return null
  return `${count.toLocaleString()} articles`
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
    () => groupWikipediaArchives(selectWikipediaArchives(library?.archives ?? [], query)),
    [library, query]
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
          Offline Wikipedia for chat and the agent. Brazier downloads the official text-only
          archives: the complete dump, or the smaller top-articles selection, for each language.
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
    </section>
  )
}

function ArchiveCard({
  archive,
  jobs,
  busy,
  onInstall,
  onRemove,
  onControl
}: {
  archive: WikipediaArchive
  jobs: readonly DownloadJob[]
  busy: boolean
  onInstall: () => void
  onRemove: () => void
  onControl: (action: 'pause' | 'resume' | 'cancel', jobId: string) => void
}): React.JSX.Element {
  const related = jobs.filter((job) => job.kind === 'wikipedia' && job.repo_id === archive.id)
  const active = related.find((job) => ACTIVE_JOB.has(job.status))
  const failed = related.find((job) => job.status === 'failed')
  const installed = archive.installed
  const update =
    installed != null && archive.in_catalog && installed.filename !== archive.filename
  const percent =
    active?.bytes_downloaded != null && active.total_bytes
      ? Math.min(100, (active.bytes_downloaded / active.total_bytes) * 100)
      : 0
  const statusText =
    active && (active.status === 'pending' || active.status === 'downloading') && active.error
      ? active.error
      : null
  const count = articleCount(archive.article_count)

  return (
    <article className="runtime-card">
      <div className="runtime-card-info">
        <strong>
          {archive.variant_label}
          {installed && !update && <span className="installed-badge">Installed</span>}
          {update && <span className="installed-badge update">Update available</span>}
        </strong>
        <span>
          {formatBytes(archive.size_bytes)}
          {archive.snapshot ? ` · ${archive.snapshot}` : ''}
          {count ? ` · ${count}` : ''}
        </span>
        {installed && update && <span>Installed snapshot {installed.snapshot}</span>}
        {archive.summary && <span>{archive.summary}</span>}
        {active && (
          <>
            <span>
              {active.status === 'paused'
                ? 'Paused'
                : active.status === 'pending'
                  ? 'Waiting in queue'
                  : `Downloading ${formatBytes(active.bytes_downloaded ?? 0)}${
                      active.total_bytes ? ` / ${formatBytes(active.total_bytes)}` : ''
                    }`}
              {statusText ? ` · ${statusText}` : ''}
            </span>
            <div className="progress-track compact">
              <div className="progress-fill" style={{ width: `${percent}%` }} />
            </div>
          </>
        )}
        {!active && failed?.error && <span className="run-error-text">{failed.error}</span>}
      </div>
      <div className="knowledge-actions">
        {active ? (
          <>
            {active.status === 'paused' ? (
              <button
                type="button"
                className="secondary-action"
                disabled={busy}
                onClick={() => onControl('resume', active.id)}
              >
                <Play size={13} />
                Resume
              </button>
            ) : (
              <button
                type="button"
                className="secondary-action"
                disabled={busy || active.status === 'pending'}
                onClick={() => onControl('pause', active.id)}
              >
                <Pause size={13} />
                Pause
              </button>
            )}
            <button
              type="button"
              className="danger-action"
              disabled={busy}
              onClick={() => onControl('cancel', active.id)}
            >
              Cancel
            </button>
          </>
        ) : (
          <>
            {archive.in_catalog && (!installed || update) && (
              <button
                type="button"
                className="secondary-action"
                disabled={busy}
                onClick={onInstall}
              >
                {busy ? <LoaderCircle className="spin" size={13} /> : <Download size={13} />}
                {update ? 'Update' : 'Download'}
              </button>
            )}
            {installed && (
              <button type="button" className="danger-action" disabled={busy} onClick={onRemove}>
                <Trash2 size={13} />
                Remove
              </button>
            )}
          </>
        )}
      </div>
    </article>
  )
}
