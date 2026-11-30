import { Database, FolderInput, LoaderCircle, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  fetchKnowledgePacks,
  importKnowledgeDocuments,
  installKnowledgePack,
  removeKnowledgePack,
  saveKnowledgeRegistry,
  type DownloadJob,
  type KnowledgePack,
  type KnowledgePackLibrary
} from '../../api'
import { downloadJobsStore, useDownloadJobSettled } from '../../downloadJobsStore'
import { ArchiveCard, type ArchiveCardItem } from './KnowledgeArchiveCard'

export type PackCategoryGroup = { key: string; label: string; packs: KnowledgePack[] }

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/** `federal-law` → `Federal law`. */
export function packCategoryLabel(category: string): string {
  const words = (category || 'other').replace(/[-_]+/g, ' ').trim()
  return words.charAt(0).toUpperCase() + words.slice(1)
}

export function packLabel(pack: KnowledgePack): string {
  return pack.partition ? `${pack.title} · ${pack.partition}` : pack.title
}

/** What a pack holds, its licence and who to credit. */
export function packDetail(pack: KnowledgePack): string {
  const count = (value: number, noun: string): string | null =>
    value > 0 ? `${value.toLocaleString()} ${noun}${value === 1 ? '' : 's'}` : null
  return [
    count(pack.documents, 'document'),
    count(pack.tables, 'table'),
    count(pack.entities, 'entity')?.replace('entitys', 'entities') ?? null,
    pack.license ? `Licence: ${pack.license}` : null,
    pack.attribution ? `Source: ${pack.attribution}` : null
  ]
    .filter(Boolean)
    .join(' · ')
}

/** Packs by category; partitions of one collection stay next to each other. */
export function groupPacks(packs: readonly KnowledgePack[], query: string): PackCategoryGroup[] {
  const needle = query.trim().toLowerCase()
  const groups = new Map<string, KnowledgePack[]>()
  for (const pack of packs) {
    const matches =
      !needle ||
      [pack.id, pack.title, pack.summary, pack.category, pack.partition, pack.attribution].some(
        (value) => value.toLowerCase().includes(needle)
      )
    if (!matches) continue
    const key = pack.category || 'other'
    groups.set(key, [...(groups.get(key) ?? []), pack])
  }
  return [...groups.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([key, members]) => ({
      key,
      label: packCategoryLabel(key),
      packs: members.sort(
        (left, right) =>
          (left.group || left.id).localeCompare(right.group || right.id) ||
          packLabel(left).localeCompare(packLabel(right))
      )
    }))
}

/** A pack in the shape the shared card draws; versions stand in for filenames. */
export function packCardItem(pack: KnowledgePack): ArchiveCardItem {
  return {
    id: pack.id,
    summary: pack.summary,
    article_count: 0,
    size_bytes: pack.in_registry ? pack.download_bytes : pack.size_bytes,
    filename: pack.version,
    snapshot: pack.snapshot,
    in_catalog: pack.in_registry,
    installed: pack.installed
      ? { filename: pack.installed.version, snapshot: pack.installed.snapshot }
      : null
  }
}

type PackSourcesProps = {
  jobs: readonly DownloadJob[]
  busyId: string | null
  setBusyId: (id: string | null) => void
  onError: (message: string | null) => void
  onControl: (action: 'pause' | 'resume' | 'cancel', jobId: string) => void
}

/** Brazier knowledge packs from a registry, and collections imported from disk. */
export function PackSources({
  jobs,
  busyId,
  setBusyId,
  onError,
  onControl
}: PackSourcesProps): React.JSX.Element | null {
  const [library, setLibrary] = useState<KnowledgePackLibrary | null>(null)
  const [refreshing, setRefreshing] = useState(false)
  const [query, setQuery] = useState('')
  const [registryUrl, setRegistryUrl] = useState('')
  const [importName, setImportName] = useState('')
  const [importPath, setImportPath] = useState('')
  const [importLicense, setImportLicense] = useState('')

  const load = useCallback(
    async (refresh: boolean) => {
      if (refresh) setRefreshing(true)
      try {
        const next = await fetchKnowledgePacks(refresh)
        setLibrary(next)
        setRegistryUrl((current) =>
          current || next.registry_source !== 'settings' ? current : (next.registry_url ?? '')
        )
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

  const groups = useMemo(() => groupPacks(library?.packs ?? [], query), [library, query])

  async function run(id: string, action: () => Promise<unknown>, refresh = false): Promise<void> {
    setBusyId(id)
    onError(null)
    try {
      await action()
      await downloadJobsStore.refresh()
      await load(refresh)
    } catch (cause) {
      onError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  function card(pack: KnowledgePack): React.JSX.Element {
    return (
      <ArchiveCard
        key={pack.id}
        archive={packCardItem(pack)}
        label={packLabel(pack)}
        jobKind="knowledge"
        detail={packDetail(pack)}
        jobs={jobs}
        busy={busyId === pack.id || jobs.some((job) => busyId === job.id && job.repo_id === pack.id)}
        onInstall={() => void run(pack.id, () => installKnowledgePack(pack.id))}
        onRemove={() => void run(pack.id, () => removeKnowledgePack(pack.id))}
        onControl={onControl}
      />
    )
  }

  const fromEnvironment = library?.registry_source === 'environment'

  if (!library?.enabled) return null

  return (
    <div className="settings-group">
      <div className="section-label">Knowledge packs</div>
      <p className="model-help">
        Packs hold documents, tables and facts in one file. The <code>knowledge_query</code> tool
        runs read-only SQL over their tables and <code>knowledge_entity</code> looks up facts, so
        figures come from the data, not from the model&apos;s memory. Packs are listed by a
        registry; Brazier has none built in.
      </p>
      <form
        className="knowledge-toolbar"
        onSubmit={(event) => {
          event.preventDefault()
          void run(
            'knowledge-registry',
            () => saveKnowledgeRegistry(registryUrl, library?.download_hosts ?? []),
            true
          )
        }}
      >
        <input
          type="url"
          placeholder="Registry address, https://…/index.json"
          aria-label="Knowledge registry address"
          value={registryUrl}
          onChange={(event) => setRegistryUrl(event.target.value)}
        />
        <button type="submit" className="secondary-action" disabled={busyId != null}>
          Save
        </button>
        <button
          type="button"
          className="secondary-action"
          disabled={refreshing || !library?.registry_url}
          onClick={() => void load(true)}
        >
          {refreshing ? <LoaderCircle className="spin" size={14} /> : <RefreshCw size={14} />}
          Refresh
        </button>
      </form>
      {fromEnvironment && (
        <p className="model-help">
          Using {library?.registry_url} from <code>BRAZIER_KNOWLEDGE_REGISTRY</code>. An address
          saved here takes its place.
        </p>
      )}
      {library?.registry_error && (
        <p className="settings-warning">
          The registry could not be read ({library.registry_error}). Installed packs are still
          available.
        </p>
      )}
      {library && library.packs.length > 0 && (
        <div className="knowledge-toolbar">
          <input
            type="search"
            placeholder="Search packs"
            aria-label="Search packs"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </div>
      )}
      {!library ? (
        <div className="manage-placeholder">
          <LoaderCircle className="spin" size={16} />
          Loading packs…
        </div>
      ) : groups.length === 0 ? (
        <div className="manage-placeholder">
          <Database size={16} />
          {query
            ? 'No packs match that search.'
            : library.registry_url
              ? 'The registry lists no packs.'
              : 'Enter a registry address to see the packs it offers.'}
        </div>
      ) : (
        groups.map((group) => (
          <div key={group.key}>
            <div className="section-label">{group.label}</div>
            <div className="knowledge-list">{group.packs.map(card)}</div>
          </div>
        ))
      )}

      <div className="section-label">Your own documents</div>
      <p className="model-help">
        Make a folder of HTML, Markdown or text files on this computer searchable, for example a
        copy of an encyclopedia you are allowed to keep or your own notes. Nothing is uploaded or
        downloaded.
      </p>
      <form
        className="knowledge-toolbar"
        onSubmit={(event) => {
          event.preventDefault()
          void run('knowledge-import', async () => {
            await importKnowledgeDocuments({
              name: importName,
              path: importPath,
              license: importLicense
            })
            setImportName('')
            setImportPath('')
            setImportLicense('')
          })
        }}
      >
        <input
          placeholder="Name"
          aria-label="Collection name"
          value={importName}
          onChange={(event) => setImportName(event.target.value)}
        />
        <input
          placeholder="Folder or file path"
          aria-label="Folder or file path"
          value={importPath}
          onChange={(event) => setImportPath(event.target.value)}
        />
        <input
          placeholder="Licence or terms (optional)"
          aria-label="Licence or terms"
          value={importLicense}
          onChange={(event) => setImportLicense(event.target.value)}
        />
        <button
          type="submit"
          className="secondary-action"
          disabled={busyId != null || !importName.trim() || !importPath.trim()}
        >
          {busyId === 'knowledge-import' ? (
            <LoaderCircle className="spin" size={14} />
          ) : (
            <FolderInput size={14} />
          )}
          Import
        </button>
      </form>
      {library && library.imports.length > 0 && (
        <div className="knowledge-list">{library.imports.map(card)}</div>
      )}
    </div>
  )
}
