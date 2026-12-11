import { useEffect, useRef, useState } from 'react'
import { formatBytes } from '../../api'
import { errorText } from '../../errorText'
import { useDialogOverlay } from '../../hooks/useDialogOverlay'
import { generationFit, generationFitLabel } from './quant'
import type { HardwareInfo } from '../../api'
import {
  pirateAction, pirateAdd, pirateCatalogue, pirateClient, pirateFilePath, pirateModel,
  pirateSettings, pirateStatus, pirateUpdate, pirateSaveKey,
  type PirateCatalogue, type PirateClient, type PiratePreview, type PirateSettings, type PirateTorrent
} from '../../piratefaceApi'

export function PirateFace({ hardware }: { hardware: HardwareInfo | null }): React.JSX.Element {
  const [query, setQuery] = useState('')
  const [catalogue, setCatalogue] = useState<PirateCatalogue | null>(null)
  const [client, setClient] = useState<PirateClient | null>(null)
  const [settings, setSettings] = useState<PirateSettings | null>(null)
  const [preview, setPreview] = useState<PiratePreview | null>(null)
  const [repo, setRepo] = useState('')
  const [quant, setQuant] = useState<string>()
  const [selected, setSelected] = useState<string[]>([])
  const [engine, setEngine] = useState('files')
  const [acknowledged, setAcknowledged] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [key, setKey] = useState('')
  const generation = useRef(0)
  const [pendingDownload, setPendingDownload] = useState<(() => Promise<unknown>) | null>(null)
  const seedingDialog = useDialogOverlay(pendingDownload !== null, () => { if (!busy) setPendingDownload(null) })

  function download(work: () => Promise<unknown>): void {
    if (!settings) return
    if (settings.seeding_enabled == null) { setPendingDownload(() => work); return }
    void run(work)
  }
  async function chooseSeeding(enabled: boolean): Promise<void> {
    if (!settings || !pendingDownload) return
    const work = pendingDownload
    await run(async () => {
      const next = { ...settings, seeding_enabled: enabled }
      await pirateSettings(next)
      setSettings(next); setPendingDownload(null)
      await work()
    })
  }

  useEffect(() => {
    let live = true
    const refresh = async (): Promise<void> => {
      try {
        const [catalogue, client] = await Promise.all([pirateCatalogue(query), pirateClient()])
        if (!live) return
        setCatalogue(catalogue); setClient(client); setSettings((old) => old ? { ...old, seeding_enabled: client.settings.seeding_enabled } : client.settings)
      } catch (cause) { if (live) setError(errorText(cause)) }
    }
    void refresh()
    const interval = setInterval(() => void refresh(), 3000)
    return () => { live = false; clearInterval(interval) }
  }, [query])
  useEffect(() => () => { generation.current++ }, [])

  async function run(work: () => Promise<unknown>): Promise<void> {
    setBusy(true); setError(null); setNotice(null)
    try { await work(); setClient(await pirateClient()); setCatalogue(await pirateCatalogue(query)) }
    catch (cause) { setError(errorText(cause)) }
    finally { setBusy(false) }
  }
  async function open(repo: string, quant?: string): Promise<void> {
    const request = ++generation.current
    setBusy(true); setError(null); setPreview(null); setAcknowledged(false); setRepo(repo); setQuant(quant)
    try {
      const found = await pirateModel(repo, quant)
      if (request !== generation.current) return
      setPreview(found)
      const ggufs = found.files.filter((f) => f.path.toLowerCase().endsWith('.gguf'))
      setSelected(ggufs.length ? [] : found.files.map((f) => f.path))
      setEngine(ggufs.length ? 'llama.cpp' : 'files')
    } catch (cause) { if (request === generation.current) setError(errorText(cause)) }
    finally { if (request === generation.current) setBusy(false) }
  }

  return <section>
    <header className="manage-heading"><h2>Pirate Face</h2>
      <p>Browse the offline model index, download verified model torrents, and seed copies for others.</p>
    </header>
    <p className="model-help">Peers can see your public IP address. Downloading and seeding use disk space and upload bandwidth.
      Transfers run on the selected host and continue while its Brazier daemon runs.</p>
    {error && <p role="alert" className="pirate-error">{error}</p>}
    {notice && <p role="status">{notice}</p>}
    <div className="settings-group">
      <div className="setting-row"><span>{catalogue?.count.toLocaleString() ?? 'No'} models · {catalogue?.build ? `build ${catalogue.build}` : 'Index not downloaded'}</span>
        <button className="secondary-action" disabled={busy || !settings || catalogue?.updating} onClick={() => download(pirateUpdate)}>
          {catalogue?.updating ? 'Updating index…' : catalogue?.build ? 'Update model list' : 'Download model list'}
        </button>
      </div>
      {catalogue?.error && <p role="alert" className="pirate-error">{catalogue.error} Your previous catalogue is retained.</p>}
      <label className="pirate-search">Search cached models or enter owner/model
        <input value={query} onChange={(event) => setQuery(event.target.value)} placeholder="Qwen, GGUF, mlx…" />
      </label>
      {query.trim().split('/').length === 2 && <button className="chip-button" disabled={busy} onClick={() => void open(query.trim())}>Look up {query.trim()}</button>}
      <p className="model-help">{catalogue?.matches ?? 0} matches. Best hardware fits first, with Brazier’s recommended models prioritized. Showing up to 100. Size estimates need confirmation when choosing files.</p>
      <div className="pirate-results">
        {catalogue?.models.map((entry) => <div key={entry.infohash} className="setting-row">
          <span>{entry.repo}<br /><small className="model-help">{entry.recommended ? 'Brazier pick · ' : ''}{entry.fit === 'unsupported' ? 'Requires Apple Silicon' : `Estimated: ${generationFitLabel(entry.fit)}`}
            {entry.estimated_weight_bytes != null ? ` · ~${formatBytes(entry.estimated_weight_bytes)}` : ''}{entry.recommended_quant ? ` · ${entry.recommended_quant}` : ''}<br />{entry.fit_note}</small></span><button className="chip-button" disabled={busy} onClick={() => void open(entry.repo)}>Choose files</button>
        </div>)}
      </div>
    </div>
    {preview && <div className="settings-group">
      <div className="setting-row"><strong>{repo}</strong><a className="inline-link" href={`https://pirateface.co/${repo}`} target="_blank" rel="noreferrer">Model & license</a></div>
      <p className="model-help">Revision {preview.listing.revision.slice(0, 12)} · {preview.listing.seeders ?? '?'} seeders</p>
      {preview.listing.quants.length > 1 && <label>Variant<select value={quant ?? preview.listing.quants[0]?.quant} disabled={busy} onChange={(e) => void open(repo, e.target.value)}>
        {preview.listing.quants.map((q) => <option key={q.quant} value={q.quant}>{q.files?.find((f) => f.path.endsWith('.gguf'))?.path ?? q.quant}</option>)}
      </select></label>}
      <div className="setting-row"><button className="chip-button" onClick={() => setSelected(preview.files.map((f) => f.path))}>Select all</button>
        <button className="chip-button" onClick={() => setSelected([])}>Clear selection</button>
        <span>{formatBytes(preview.files.filter((f) => selected.includes(f.path)).reduce((n, f) => n + f.size, 0))} selected</span></div>
      <div className="pirate-files">{preview.files.map((file) => <label key={file.path} className="settings-toggle">
        <input type="checkbox" checked={selected.includes(file.path)} onChange={(e) => setSelected((old) => e.target.checked ? [...old, file.path] : old.filter((path) => path !== file.path))} />
        <span>{file.path} · {formatBytes(file.size)}</span>
      </label>)}</div>
      <label>After download<select value={engine} onChange={(e) => setEngine(e.target.value)}>
        <option value="files">Keep files in torrent storage</option><option value="llama.cpp">Install GGUF in model library</option>
        <option value="mlx-lm">Install MLX text snapshot</option><option value="mlx-vlm">Install MLX vision snapshot</option>
      </select></label>
      <p className="model-help">For split GGUFs, select every shard. MLX snapshots need all weights, configuration, and tokenizer files. Installed models use a separate copy.</p>
      <p className="model-help">Selected files: {generationFitLabel(generationFit(selected.length ? preview.files.filter((f) => selected.includes(f.path)).reduce((n, f) => n + f.size, 0) : null, hardware))}</p>
      <label className="settings-toggle"><input type="checkbox" checked={acknowledged} onChange={(e) => setAcknowledged(e.target.checked)} />
        <span>I have reviewed the model license and agree to download and share these files with peers.</span></label>
      <div className="build-form-actions">
        <button className="primary-action" disabled={busy || !settings || !acknowledged || !selected.length} onClick={() => download(async () => {
          await pirateAdd(repo, quant, selected, engine); setNotice('Torrent added. Verified models appear in your library when installation finishes.')
        })}>Download</button>
        <button className="secondary-action" disabled={busy || settings?.seeding_enabled !== true || !acknowledged || !selected.length} onClick={() => void run(async () => {
          await pirateAdd(repo, quant, selected, 'files', true); setNotice('Existing HF files verified and added for seeding.')
        })}>Seed existing HF files</button>
      </div>
    </div>}
    {settings && <form className="settings-group" onSubmit={(e) => { e.preventDefault(); void run(() => pirateSettings(settings)) }}>
      <label className="settings-toggle"><input type="checkbox" checked={settings.seeding_enabled === true} disabled={busy} onChange={(e) => {
        const next = { ...settings, seeding_enabled: e.target.checked }
        void run(async () => { await pirateSettings(next); setSettings(next) })
      }} /><span>Seed completed downloads, including the model index</span></label>
      <p className="model-help">Turning this off stops sharing completed torrents. Torrent downloads still share pieces while downloading. This choice is saved on the selected host.</p>
      <div className="section-label">Torrent limits</div>
      <div className="settings-grid">{(['download_kib', 'upload_kib', 'seed_ratio'] as const).map((key) => <label key={key}>
        <span>{key === 'download_kib' ? 'Download KiB/s' : key === 'upload_kib' ? 'Upload KiB/s' : 'Stop seeding at ratio'}</span>
        <input type="number" min="0" max={key === 'seed_ratio' ? 1000 : 4000000} step={key === 'seed_ratio' ? 0.1 : 1} value={settings[key]} onChange={(e) => setSettings({ ...settings, [key]: Number(e.target.value) })} />
      </label>)}</div>
      <p className="model-help">0 means unlimited. Pause a torrent to stop its transfers. Removing it keeps downloaded and installed files.</p>
      <button type="submit" className="secondary-action" disabled={busy}>Save limits</button>
    </form>}
    <form className="settings-group" onSubmit={(e) => { e.preventDefault(); void run(async () => { await pirateSaveKey(key.trim()); setKey(''); setNotice('Pirate Face key saved on this host.') }) }}>
      <label>Optional Pirate Face key<input type="password" autoComplete="off" value={key} onChange={(e) => setKey(e.target.value)} placeholder="pfct_…" /></label>
      <p className="model-help">For license-gated models, accept the terms on Pirate Face and save your community key from <a className="inline-link" href="https://pirateface.co/settings" target="_blank" rel="noreferrer">Settings</a>. The host sends it only to pirateface.co.</p>
      <div className="build-form-actions"><button className="secondary-action" disabled={busy || !key.trim()} type="submit">Save key</button>
        <button className="chip-button" disabled={busy} type="button" onClick={() => void run(() => pirateSaveKey(''))}>Remove saved key</button></div>
    </form>
    <div className="settings-group"><div className="section-label">Torrent client</div>
      {!client?.torrents.length && <p className="model-help">No torrents yet. Download the model list to begin.</p>}
      {client?.torrents.map((torrent) => <TorrentRow key={torrent.hash} torrent={torrent} busy={busy} run={run} download={download} seeding={settings?.seeding_enabled === true} />)}
    </div>
    {pendingDownload && <div className="menu-backdrop model-settings-backdrop" ref={seedingDialog} onMouseDown={() => { if (!busy) setPendingDownload(null) }}>
      <div className="model-settings-modal" role="dialog" aria-modal="true" aria-labelledby="pirate-seed-title" onMouseDown={(e) => e.stopPropagation()}>
        <header className="model-settings-head"><strong id="pirate-seed-title">Seed completed Pirate Face downloads?</strong></header>
        <div className="model-settings-body"><p>Help others download by continuing to share models and the index after they finish.</p>
          <p>Seeding uses upload bandwidth and peers can see your public IP address. Torrent downloads still share pieces while downloading. You can change this in the seeding toggle anytime.</p></div>
        <footer className="model-settings-foot"><button className="chip-button" disabled={busy} onClick={() => setPendingDownload(null)}>Cancel</button>
          <button className="secondary-action" disabled={busy} data-autofocus onClick={() => void chooseSeeding(false)}>Don’t seed after download</button>
          <button className="primary-action" disabled={busy} onClick={() => void chooseSeeding(true)}>Enable seeding</button></footer>
      </div>
    </div>}
  </section>
}

function TorrentRow({ torrent, busy, run, download, seeding }: { torrent: PirateTorrent; busy: boolean; run: (work: () => Promise<unknown>) => Promise<void>; download: (work: () => Promise<unknown>) => void; seeding: boolean }): React.JSX.Element {
  const stats = torrent.stats
  const live = stats?.live
  const [files, setFiles] = useState<string[] | null>(null)
  const action = (name: string): void => { void (['resume', 'recheck', 'fallback'].includes(name) ? download : run)(() => pirateAction(torrent.hash, name)) }
  const seedingOff = torrent.seed_paused && torrent.installed && !seeding
  return <article className="runtime-card pirate-torrent">
    <div className="setting-row"><strong>{torrent.repo}</strong><span>{pirateStatus(torrent)}</span></div>
    <progress max={Math.max(1, stats?.total_bytes ?? 1)} value={stats?.progress_bytes ?? 0} aria-label={`${torrent.repo} progress`} />
    <p className="model-help">{formatBytes(stats?.progress_bytes ?? 0)} / {formatBytes(stats?.total_bytes ?? 0)} · Uploaded {formatBytes(stats?.uploaded_bytes ?? 0)} · Ratio {((stats?.uploaded_bytes ?? 0) / Math.max(1, stats?.total_bytes ?? 1)).toFixed(2)}</p>
    {live && <p className="model-help">↓ {formatBytes(live.download_speed.mbps * 1024 * 1024)}/s · ↑ {formatBytes(live.upload_speed.mbps * 1024 * 1024)}/s · {live.snapshot.peer_stats.live} peers ({live.snapshot.peer_stats.live_seeders} seeds) · {live.snapshot.peer_stats.seen} seen</p>}
    {(torrent.error || stats?.error) && <p className="pirate-error" role="alert">{torrent.error ?? stats?.error}</p>}
    <div className="build-form-actions">
      <button className="chip-button" disabled={busy || seedingOff} onClick={() => action(!torrent.http_fallback && (stats?.state === 'paused' || !stats) ? 'resume' : 'pause')}>{seedingOff ? 'Seeding off' : !torrent.http_fallback && (stats?.state === 'paused' || !stats) ? 'Resume' : 'Pause'}</button>
      <button className="chip-button" disabled={busy || torrent.http_fallback} onClick={() => action('recheck')}>Recheck</button>
      {torrent.engine !== 'index' && <button className="chip-button" disabled={busy || torrent.http_fallback} onClick={() => action('fallback')} title="Fetch missing files from the pinned HF revision, verify their SHA-256, then recheck and seed">HTTP fallback</button>}
      <button className="chip-button" disabled={busy} onClick={() => action('remove')}>Remove · keep files</button>
    </div>
    <details><summary>Files & details</summary>
      <p className="model-help">{torrent.hash} · {torrent.revision}<br />Saved on host: {torrent.details?.output_folder}</p>
      {torrent.details?.files.filter((f) => !f.attributes.padding).map((file) => {
        const path = pirateFilePath(file.name, torrent.selected)
        return <label key={file.name} className="settings-toggle"><input type="checkbox" disabled={busy || torrent.engine === 'index'} checked={(files ?? torrent.selected).includes(path)} onChange={(e) => setFiles((old) => e.target.checked ? [...(old ?? torrent.selected), path] : (old ?? torrent.selected).filter((f) => f !== path))} /><span>{path} · {formatBytes(file.length)}</span></label>
      })}
      {files && <button className="chip-button" disabled={busy || !files.length || torrent.http_fallback} onClick={() => download(async () => { await pirateAction(torrent.hash, 'files', files); setFiles(null) })}>Apply file selection</button>}
    </details>
  </article>
}
