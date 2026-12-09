import { useEffect, useState } from 'react'
import { request } from '../daemonClient'

type Option = { id: string; label: string; files: string[] }
type Group = { id: string; label: string; min: number; max: number; options: Option[] }
type Entry = { id: string; label: string; groups: Group[]; recommended?: { label: string; choices: Record<string,string[]> } }
type Setting = { type: string; title: string; description?: string; default?: unknown; minimum?: number; maximum?: number; enum?: unknown[] }
type Recipe = {
  id: string
  display_name: string
  version: string
  install: { method: string; requires_checkout?: boolean; repository?: string; source_revision?: string }
  launch: { argv: string[] }
  settings?: { engine: { properties: Record<string, Setting> } }
  models: { catalog: Entry[] }
}
type Registration = { manifest: Recipe; executable: string; engine_dir?: string; models: { model_ref: string; path: string }[] }
type InstallPlan = { package: { request: Registration; executable_sha256: string }; setup: { label: string; program: string; args: string[] }[]; plan_hash: string; warning: string }
type DownloadPlan = { bundle: { files: { source: string; path: string }[] }; plan_hash: string; bytes_local: number; bytes_to_fetch: number }
const root = '/api/v1/engines'
const post = <T,>(url: string, body: unknown) => request<T>(url, { method: 'POST', body: JSON.stringify(body) })
const mib = (bytes: number) => (bytes / (1024 * 1024)).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' MiB'

export function ExtensionEngines({ downloads }: { downloads?: boolean }): React.JSX.Element | null {
  const [recipes, setRecipes] = useState<Recipe[]>([])
  const [installed, setInstalled] = useState<Recipe[]>([])
  const [error, setError] = useState('')
  const [selected, setSelected] = useState('')
  async function reload(): Promise<void> {
    const inventory = await request<{ extensions?: { request: Registration }[] }>(root)
    const engines = (inventory.extensions ?? []).map((p) => p.request.manifest)
    if (downloads) {
      setInstalled(await Promise.all(engines.map(async (m) => ({
        ...m, models: await request<{catalog:Entry[]}>(root + '/' + encodeURIComponent(m.id) + '/models/catalog')
      }))))
    } else setInstalled(engines)
    if (!downloads && inventory.extensions) {
      setRecipes((await request<{ recipes: Recipe[] }>(root + '/recipes')).recipes)
    }
  }
  useEffect(() => { void reload().catch((e: Error) => setError(e.message)) }, [downloads])
  const options = downloads ? installed.filter((r) => r.models.catalog.length) : [...recipes, ...installed.filter((m) => !recipes.some((r) => r.id === m.id))]
  const recipe = options.find((r) => r.id === selected) ?? options[0]
  if (downloads && !recipe && !error) return null
  return <section className="manage-section">
    <h3>{downloads ? 'Recipe model downloads' : 'Extension engines'}</h3>
    {!downloads && <label>Open another engine.json <input type="file" accept=".json" onChange={async (event) => {
      const file = event.target.files?.[0]
      if (!file) return
      try {
        const candidate = JSON.parse(await file.text()) as Recipe
        if (!candidate.id || !candidate.display_name || !Array.isArray(candidate.launch?.argv) || !candidate.install) throw new Error('Expected an engine manifest')
        candidate.models ??= { catalog: [] }
        setRecipes((r) => [...r.filter((m) => m.id !== candidate.id), candidate])
        setSelected(candidate.id)
      } catch (e) { setError(String(e)) }
    }} /></label>}
    {error && <p role="alert">{error}</p>}
    {recipe && <>
      <label>Engine <select value={recipe.id} onChange={(e) => setSelected(e.target.value)}>
        {options.map((r) => <option key={r.id} value={r.id}>{r.display_name}</option>)}
      </select></label>
      {downloads
        ? <Catalog key={recipe.id} recipe={recipe} />
        : installed.some((r) => r.id === recipe.id)
          ? <Configuration key={recipe.id} recipe={installed.find((r) => r.id === recipe.id)!} done={reload} />
          : <Install key={recipe.id} recipe={recipe} done={reload} />}
    </>}
  </section>
}

function Install({ recipe, done }: { recipe: Recipe; done: () => Promise<void> }): React.JSX.Element {
  const managed = recipe.install.method === 'recipe'
  const [executable, setExecutable] = useState('')
  const [directory, setDirectory] = useState('')
  const [native, setNative] = useState('')
  const needsNative = recipe.launch.argv.includes('{native_executable}')
  const [model, setModel] = useState('')
  const [path, setPath] = useState('')
  const [plan, setPlan] = useState<InstallPlan>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  async function submit(): Promise<void> {
    setBusy(true)
    setError('')
    try {
      if (managed) {
        const reviewed = await post<InstallPlan>(root + '/install-plan', { manifest: recipe, models: [] })
        setPlan(reviewed)
        await post(root + '/install', { request: reviewed.package.request, plan_hash: reviewed.plan_hash })
        await done()
      } else if (plan) {
        await post(root + '/install', { request: plan.package.request, plan_hash: plan.plan_hash })
        await done()
      } else {
        setPlan(await post<InstallPlan>(root + '/install-plan', {
          manifest: recipe, executable, engine_dir: directory || null, native_executable: native || null,
          models: model && path ? [{ model_ref: model, path }] : []
        }))
      }
    } catch (e) { setError(String(e)); setPlan(undefined) } finally { setBusy(false) }
  }
  return <fieldset disabled={busy} onChange={() => setPlan(undefined)}>
    {managed ? <p>Downloads the pinned engine source and sets up an isolated environment on the inference host. Requires uv and Git; Strata also needs a C++ toolchain and the platform GPU SDK. Model weights are available in Downloads after setup.</p> : <>
    <label>{recipe.install.method === 'local-binary' ? 'Executable to copy from host' : 'Executable on host'} <input value={executable} onChange={(e) => setExecutable(e.target.value)} /></label>
    {needsNative && <label>Native engine binary on host <input value={native} onChange={(e) => setNative(e.target.value)} /></label>}
    {recipe.install.requires_checkout && <label>Pinned checkout on host <input value={directory} onChange={(e) => setDirectory(e.target.value)} /></label>}
    <label>Local model name <input value={model} onChange={(e) => setModel(e.target.value)} /></label>
    <label>Model path or prepared config on host <input value={path} onChange={(e) => setPath(e.target.value)} /></label>
    </>}
    {managed && <details><summary>Source and setup</summary><p>{recipe.install.repository} · {recipe.install.source_revision}</p><p>This engine runs with access to your account and network.</p></details>}
    {plan && (managed
      ? <p role="status">Setting up the engine. This can take several minutes.</p>
      : <><p>{plan.warning}</p><details open><summary>Install plan</summary><pre>{JSON.stringify(plan, null, 2)}</pre></details></>)}
    {error && <p role="alert">{error}</p>}
    <button className="chip-button" disabled={!managed && (!executable || (needsNative && !native) || Boolean(model) !== Boolean(path) || Boolean(recipe.install.requires_checkout && !directory))} onClick={() => void submit()}>
      {managed ? busy ? 'Downloading and setting up…' : 'Download and set up' : plan ? 'Confirm installation' : 'Review installation'}
    </button>
  </fieldset>
}

function Catalog({ recipe }: { recipe: Recipe }): React.JSX.Element {
  const [model, setModel] = useState(recipe.models.catalog[0].id)
  const entry = recipe.models.catalog.find((e) => e.id === model)!
  return <>
    <label>Model <select value={model} onChange={(e) => setModel(e.target.value)}>
      {recipe.models.catalog.map((e) => <option key={e.id} value={e.id}>{e.label}</option>)}
    </select></label>
    <Selection key={model} entry={entry} engine={recipe.id} />
  </>
}

function Selection({ entry, engine }: { entry: Entry; engine: string }): React.JSX.Element {
  const [choices, setChoices] = useState<Record<string, string[]>>(() => ({ ...Object.fromEntries(entry.groups.map((g) =>
    [g.id, g.min === g.options.length ? g.options.map((o) => o.id) : []])), ...entry.recommended?.choices }))
  const [plan, setPlan] = useState<DownloadPlan>()
  const [message, setMessage] = useState('')
  const [busy, setBusy] = useState(false)
  const valid = entry.groups.every((g) => choices[g.id].length >= g.min && choices[g.id].length <= g.max)
  async function submit(): Promise<void> {
    const url = root + '/' + encodeURIComponent(engine) + '/models/download'
    const selection = { model: entry.id, choices }
    setBusy(true)
    setMessage('')
    try {
      if (plan) {
        const job = await post<{ job_id: string }>(url, { selection, plan_hash: plan.plan_hash })
        setMessage('Queued download ' + job.job_id)
        setPlan(undefined)
      } else setPlan(await post<DownloadPlan>(url + '-plan', selection))
    } catch (e) { setMessage(String(e)); setPlan(undefined) } finally { setBusy(false) }
  }
  return <fieldset disabled={busy}>
    {entry.recommended && <p>Recommended for this host · {entry.recommended.label}</p>}
    {entry.groups.map((g) => <fieldset key={g.id}><legend>{g.label} ({g.min}–{g.max})</legend>
      {g.options.map((o) => <label key={o.id}><input type="checkbox" checked={choices[g.id].includes(o.id)} onChange={(e) => {
        const next = e.target.checked ? [...(g.max === 1 ? [] : choices[g.id]), o.id] : choices[g.id].filter((id) => id !== o.id)
        setChoices({ ...choices, [g.id]: next }); setPlan(undefined); setMessage('')
      }} />{o.label}</label>)}
    </fieldset>)}
    {plan && <><p>{mib(plan.bytes_local)} available locally · {mib(plan.bytes_to_fetch)} to download</p>
      <details><summary>Selected files</summary><ul>{plan.bundle.files.map((f) => <li key={f.source + ':' + f.path}>{f.source}/{f.path}</li>)}</ul></details></>}
    <button className="chip-button" disabled={!valid} onClick={() => void submit()}>{plan ? 'Download selected files' : 'Review download'}</button>
    {message && <p role="status">{message}</p>}
  </fieldset>
}

function Configuration({ recipe, done }: { recipe: Recipe; done: () => Promise<void> }): React.JSX.Element {
  const url = root + '/' + encodeURIComponent(recipe.id)
  const [values, setValues] = useState<Record<string, unknown>>({})
  const [message, setMessage] = useState('')
  const [busy, setBusy] = useState(false)
  const [removing, setRemoving] = useState(false)
  useEffect(() => {
    let current = true
    void request<{values: Record<string,unknown>}>(url + '/settings')
      .then((r) => { if (current) setValues(r.values) })
      .catch((e) => { if (current) setMessage(String(e)) })
    return () => { current = false }
  }, [url])
  async function change(action: 'save' | 'rollback' | 'remove'): Promise<void> {
    setBusy(true)
    try {
      if (action === 'save') {
        await request(url + '/settings', { method: 'PUT', body: JSON.stringify(values) })
        setMessage('Settings saved')
      } else {
        await request(action === 'remove' ? url : url + '/rollback', { method: action === 'remove' ? 'DELETE' : 'POST' })
        await done()
        setMessage(action === 'rollback' ? 'Previous version restored' : '')
      }
    } catch (e) { setMessage(String(e)) } finally { setBusy(false) }
  }
  const properties = Object.entries(recipe.settings?.engine.properties ?? {})
  return <fieldset disabled={busy}>
    <legend>Installed · {recipe.version}</legend>
    {properties.map(([key, p]) => {
      const value = values[key] ?? p.default
      const set = (next: unknown) => setValues({ ...values, [key]: next })
      return <label key={key}>{p.title}
        {p.enum ? <select value={JSON.stringify(value)} onChange={(e) => set(JSON.parse(e.target.value))}>
          {p.enum.map((v) => <option key={JSON.stringify(v)} value={JSON.stringify(v)}>{String(v)}</option>)}
        </select> : p.type === 'boolean'
          ? <input type="checkbox" checked={value === true} onChange={(e) => set(e.target.checked)} />
          : p.type === 'array'
            ? <textarea value={Array.isArray(value) ? value.join('\n') : ''} onChange={(e) => set(e.target.value.split('\n'))} />
            : <input type={p.type === 'string' ? 'text' : 'number'} min={p.minimum} max={p.maximum}
                value={String(value ?? '')} onChange={(e) => set(p.type === 'string' ? e.target.value : e.target.valueAsNumber)} />}
        {p.description && <small>{p.description}</small>}
      </label>
    })}
    {properties.length > 0 && <button className="chip-button" onClick={() => void change('save')}>Save settings</button>}
    <button className="chip-button" onClick={() => void change('rollback')}>Restore previous version</button>
    <button className="chip-button" onClick={() => removing ? void change('remove') : setRemoving(true)}>
      {removing ? 'Confirm engine removal' : 'Remove engine'}
    </button>
    {removing && <button className="chip-button" onClick={() => setRemoving(false)}>Cancel</button>}
    {message && <p role="status">{message}</p>}
  </fieldset>
}
