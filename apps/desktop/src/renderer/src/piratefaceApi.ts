import { request } from './daemonClient'
import type { QuantFit } from './components/manage/quant'

const base = '/api/v1/models/pirateface'
export interface PirateEntry {
  repo: string; revision: string; infohash: string; build: string
  fit: QuantFit | 'unsupported'; fit_note: string; estimated_weight_bytes: number | null; recommended: boolean
  recommended_quant?: string | null
}
export interface PirateCatalogue {
  build: string | null; updated_at: number | null; count: number; matches: number
  models: PirateEntry[]; updating: boolean; error: string | null
}
export interface PirateSettings { download_kib: number; upload_kib: number; seed_ratio: number; seeding_enabled: boolean | null }
export interface PiratePreview {
  listing: { repoId: string; revision: string; infohash: string; seeders: number | null
    quants: { quant: string; revision: string; files?: { path: string }[] }[] }
  files: { index: number; path: string; size: number }[]
}
export interface PirateTorrent {
  seed_paused: boolean
  http_fallback: boolean
  hash: string; repo: string; revision: string; engine: string; installed: boolean; error: string | null
  selected: string[]
  stats: { state: string; finished: boolean; error: string | null; progress_bytes: number
    uploaded_bytes: number; total_bytes: number; file_progress: number[]
    live: { download_speed: { mbps: number }; upload_speed: { mbps: number }
      time_remaining: { human_readable: string } | null
      snapshot: { peer_stats: { live: number; live_seeders: number; seen: number } } } | null } | null
  details: { output_folder: string; files: { name: string; length: number; included: boolean
    attributes: { padding: boolean } }[] } | null
}
export interface PirateClient { settings: PirateSettings; torrents: PirateTorrent[] }
const json = (body: unknown): RequestInit => ({ method: 'POST', body: JSON.stringify(body) })
export const pirateCatalogue = (q: string): Promise<PirateCatalogue> => request(`${base}/catalogue?q=${encodeURIComponent(q)}`)
export const pirateUpdate = (): Promise<unknown> => request(`${base}/catalogue`, { method: 'POST' })
export const pirateModel = (repo: string, quant?: string): Promise<PiratePreview> => request(`${base}/model?repo=${encodeURIComponent(repo)}${quant ? `&quant=${encodeURIComponent(quant)}` : ''}`)
export const pirateClient = (): Promise<PirateClient> => request(`${base}/torrents`)
export const pirateSaveKey = (key: string): Promise<unknown> => request(`${base}/key`, { ...json({ key }), method: 'PUT' })
export const pirateAdd = (repo: string, quant: string | undefined, files: string[], engine: string, seedLocal = false): Promise<unknown> =>
  request(`${base}/torrents`, json({ repo, quant, files, engine, seed_local: seedLocal, acknowledge: true }))
export const pirateAction = (hash: string, action: string, files?: string[]): Promise<unknown> =>
  request(`${base}/torrents/${hash}`, json({ action, files }))
export const pirateSettings = (settings: PirateSettings): Promise<unknown> =>
  request(`${base}/settings`, { ...json(settings), method: 'PUT' })

export function pirateFilePath(name: string, selected: string[]): string {
  if (selected.includes(name)) return name
  const rest = name.slice(name.indexOf('/') + 1)
  return selected.includes(rest) ? rest : name
}
export function pirateStatus(torrent: PirateTorrent): string {
  if (torrent.http_fallback) return 'Downloading from Hugging Face'
  if (torrent.error || torrent.stats?.error) return 'Error'
  if (torrent.seed_paused) return torrent.installed ? 'Ready · seeding off' : torrent.stats?.finished ? 'Verifying' : 'Waiting for seeding choice'
  if (torrent.stats?.state === 'paused') return 'Paused'
  if (torrent.stats?.finished) return torrent.installed ? (torrent.engine === 'index' ? 'Index ready · seeding' : 'Ready · seeding') : 'Verifying'
  return torrent.stats?.state === 'live' ? 'Downloading' : 'Checking files'
}
