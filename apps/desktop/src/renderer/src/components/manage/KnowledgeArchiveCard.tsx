import { Download, LoaderCircle, Pause, Play, Trash2 } from 'lucide-react'
import { formatBytes, type DownloadJob } from '../../api'

const ACTIVE_JOB = new Set(['pending', 'downloading', 'paused'])

/** What a card needs from an archive, whichever catalogue lists it. */
export type ArchiveCardItem = {
  id: string
  summary: string
  article_count: number
  size_bytes: number
  filename: string
  snapshot: string
  in_catalog: boolean
  installed: { filename: string; snapshot: string } | null
}

function articleCount(count: number): string | null {
  if (!Number.isFinite(count) || count <= 0) return null
  return `${count.toLocaleString()} articles`
}

export function ArchiveCard({
  archive,
  label,
  jobKind,
  detail,
  jobs,
  busy,
  onInstall,
  onRemove,
  onControl
}: {
  archive: ArchiveCardItem
  label: string
  /** `kind` of the download jobs that install this archive. */
  jobKind: string
  detail?: string | null
  jobs: readonly DownloadJob[]
  busy: boolean
  onInstall: () => void
  onRemove: () => void
  onControl: (action: 'pause' | 'resume' | 'cancel', jobId: string) => void
}): React.JSX.Element {
  const related = jobs.filter((job) => job.kind === jobKind && job.repo_id === archive.id)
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
          {label}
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
        {detail && <span>{detail}</span>}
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
