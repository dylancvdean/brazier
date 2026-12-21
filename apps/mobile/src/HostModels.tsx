import { ChevronDown } from 'lucide-react-native';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Alert, AppState, Linking, Pressable, ScrollView, Text, View } from 'react-native';
import type { PairingScope } from '../../../packages/pairing/src/invite.ts';
import { type daemonClient, DaemonError, UnreachableError, type DownloadJob } from './api.ts';
import {
  downloadGroupId, downloadGroups, transferLabel, transferTitle, bundleBytes, capabilityTags, CATEGORY_BLURBS, CATEGORY_LABELS, defaultDiscoverEngine, deleteWarning, discoverEngines,
  engineLabel, fit, FIT_LABELS, groupQuants, heldJobs, isExternalModel, isModelJob, isRemoteModel, jobIsOpen, jobPercent, jobStatus,
  jobTitle, LIBRARY_SORTS, libraryDiskBytes, managementNotice, modelEngine, modelName, repoCards, resolveBundle,
  selectLibrary, setupIsOpen, setupRequest, variantChoices, variantInstalled, type Bundle, type BundleRecommendation, type DiscoverEngine,
  type HostHardware, type HostModel, type HubFiles, type HubModel, type LibrarySort, type ModelSettings as SavedSettings,
  type ModelTrust, type Quant, type Recommendations, type RepoCard, type TokenStatus,
} from './hostModels.ts';
import { formatBytes } from './local/huggingface.ts';
import { ModelSettings } from './ModelSettings.tsx';
import { friendlyName, modelTitle } from './modelNames.ts';
import { modelKindFor, profileCount, type HostDefaults } from './modelSettings.ts';
import { useTheme } from './theme.ts';
import { SelectionMark, Glyph, Action, Busy, dragDismiss, ErrorText, errorText, KeyboardScreen, Sheet, TextInput, useStyles, Header } from './ui.tsx';

type Client = ReturnType<typeof daemonClient>;
type Tab = 'library' | 'recommended' | 'download';
const TABS: readonly (readonly [Tab, string])[] = [['library', 'Library'], ['recommended', 'Recommended'], ['download', 'Download']];
const SEARCH_PAUSE = 400;
const JOBS_EVERY_MS = 2_000;

type Opened = { loading: true } | { files: HubFiles | null; trust: ModelTrust };

/**
 * The model library of the paired host, managed from the phone as the desktop app manages it: what is installed,
 * each model's saved settings, what the host recommends, Hugging Face search, and the download queue.
 */
export function HostModels({ client, scopes, hostName, blocked, onChanged, onUnauthorized, onClose }: {
  /** Null until the host has proved its identity: the paired key is not sent before that. */
  client: Client | null; scopes: readonly PairingScope[] | null; hostName: string;
  /** Why the host cannot be used at all, when it cannot. */
  blocked: string | null;
  /** The set of installed models changed, so other screens should list them again. */
  onChanged: () => void; onUnauthorized: (error: unknown) => void; onClose: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const canManage = scopes?.includes('management') === true;
  const [tab, setTab] = useState<Tab>('library');
  const [models, setModels] = useState<HostModel[] | null>(null);
  const [settings, setSettings] = useState<SavedSettings | null>(null);
  const [defaults, setDefaults] = useState<(HostDefaults & { hardware: HostHardware }) | null>(null);
  const [expandedGroup, expandGroup] = useState('');
  const [jobs, setJobs] = useState<DownloadJob[]>([]);
  // Downloads that an unfinished recommended install still reads its progress from.
  const [held, setHeld] = useState<Set<string>>(new Set());
  const setupsOpen = useRef(true);
  const [configuring, setConfiguring] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<LibrarySort>('largest');
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  // The host stopped answering after it had been reached: what was loaded stays on screen.
  const [unreachable, setUnreachable] = useState(false);
  const [recommendations, setRecommendations] = useState<Recommendations | null>(null);
  const [bundles, setBundles] = useState<Bundle[] | null>(null);
  const [allBundles, setAllBundles] = useState(false);
  const [choices, setChoices] = useState<Record<string, Record<number, string>>>({});
  const [variantPicker, setVariantPicker] = useState<{ bundle: Bundle; index: number } | null>(null);
  const [token, setToken] = useState<TokenStatus | null>(null);
  const [tokenDraft, setTokenDraft] = useState('');
  const [engineChoice, setEngine] = useState<DiscoverEngine | null>(null);
  const [search, setSearch] = useState('');
  const [found, setFound] = useState<{ key: string; results: HubModel[] } | null>(null);
  const [searchError, setSearchError] = useState('');
  const [opened, setOpened] = useState<Record<string, Opened>>({});
  const [expanded, setExpanded] = useState<string | null>(null);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;
  const onUnauthorizedRef = useRef(onUnauthorized);
  onUnauthorizedRef.current = onUnauthorized;

  /** Words a failure, and tells the app when the host no longer accepts this phone at all. */
  function describe(cause: unknown): string {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorizedRef.current(cause);
    if (cause instanceof DaemonError && cause.status === 403) {
      return `${hostName} refused: this phone is no longer paired with host management. Pair again with it turned on.`;
    }
    return errorText(cause);
  }
  const describeRef = useRef(describe);
  describeRef.current = describe;

  async function loadLibrary(active: () => boolean = () => true) {
    if (!client) return;
    const [nextModels, nextSettings] = await Promise.all([
      client.library(), canManage ? client.modelSettings() : Promise.resolve(null),
    ]);
    if (!active()) return;
    setModels(nextModels);
    setSettings(nextSettings);
  }

  // The library and the queue are kept current while the screen is open; a host that stops answering keeps
  // what was last loaded on screen and is asked again until it comes back.
  useEffect(() => {
    if (!client || blocked) return;
    let active = true;
    let completed: Set<string> | null = null;
    let loaded = false;
    let running = false;
    const tick = async () => {
      if (running || AppState.currentState !== 'active') return;
      running = true;
      try {
        if (!loaded) {
          await loadLibrary(() => active);
          loaded = true;
        }
        if (canManage) {
          const next = (await client.downloadJobs()).filter(isModelJob);
          if (!active) return;
          setJobs(next);
          // The host finishes a recommended install by itself; its installs are listed for as long as one
          // is unfinished, to know which downloads it still needs.
          if (setupsOpen.current) {
            const setups = await client.setups();
            if (!active) return;
            setupsOpen.current = setups.some(setupIsOpen);
            setHeld(heldJobs(setups));
          }
          const done = new Set(next.filter((job) => job.status === 'completed').map((job) => job.id));
          // A download that finished since the last look put a model in the library.
          if (completed && [...done].some((id) => !completed!.has(id))) {
            await loadLibrary(() => active);
            void client.bundles().then((list) => { if (active) setBundles(list); }, () => undefined);
            onChangedRef.current();
          }
          completed = done;
        }
        if (active) { setUnreachable(false); setError((shown) => shown === loadFailed.current ? '' : shown); }
      } catch (cause) {
        if (!active) return;
        if (cause instanceof UnreachableError) {
          setUnreachable(true);
          // The library is asked for again once the host is back, since it may have changed meanwhile.
          loaded = false;
        } else {
          loadFailed.current = describeRef.current(cause);
          setError(loadFailed.current);
        }
      } finally {
        running = false;
      }
    };
    void tick();
    const timer = setInterval(() => void tick(), JOBS_EVERY_MS);
    return () => { active = false; clearInterval(timer); };
  // `loadLibrary` reads only what is listed here.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, canManage, blocked]);
  const loadFailed = useRef('');

  useEffect(() => {
    if (!client || !canManage || blocked) return;
    let active = true;
    void client.hostDefaults().then((next) => { if (active) setDefaults(next); }, () => undefined);
    return () => { active = false; };
  }, [client, canManage, blocked]);

  const engine = engineChoice ?? defaultDiscoverEngine(defaults?.hardware ?? null);
  const bundlesShown = tab === 'download' && engine === 'stable-diffusion.cpp';
  useEffect(() => {
    if (!client || !canManage || blocked || unreachable) return;
    let active = true;
    const failed = (cause: unknown) => { if (active) setError(describeRef.current(cause)); };
    if (tab === 'recommended' && !recommendations) {
      void client.recommendations().then((next) => { if (active) setRecommendations(next); }, failed);
    }
    if ((tab === 'recommended' || bundlesShown) && !bundles) {
      void client.bundles().then((next) => { if (active) setBundles(next); }, failed);
    }
    if (tab !== 'library' && !token) void client.hubToken().then((next) => { if (active) setToken(next); }, () => undefined);
    return () => { active = false; };
  }, [client, canManage, blocked, unreachable, tab, bundlesShown, recommendations, bundles, token]);

  // Typing searches the Hub through the host; an empty search shows what is popular.
  const searchKey = `${engine}\n${search.trim()}`;
  const searching = tab === 'download' && !bundlesShown;
  useEffect(() => {
    if (!client || !canManage || blocked || !searching) return;
    const abort = new AbortController();
    const timer = setTimeout(() => {
      client.searchHub(search.trim(), engine, abort.signal).then((results) => {
        if (abort.signal.aborted) return;
        setFound({ key: searchKey, results });
        setSearchError('');
      }, (cause: unknown) => { if (!abort.signal.aborted) setSearchError(describeRef.current(cause)); });
    }, search.trim() ? SEARCH_PAUSE : 0);
    return () => { clearTimeout(timer); abort.abort(); };
  // `searchKey` stands for the engine and the text.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, canManage, blocked, searching, searchKey, unreachable]);

  async function run(id: string, action: () => Promise<unknown>, done = '') {
    setBusy(id);
    setError('');
    setNotice('');
    try {
      await action();
      setNotice(done);
    } catch (cause) {
      setError(cause instanceof UnreachableError ? `Could not reach ${hostName}. Nothing was changed: try again when it is back.` : describe(cause));
    } finally {
      setBusy(null);
    }
  }
  const queued = (what: string) => `${what} is queued on ${hostName}. It keeps downloading if you leave this screen.`;
  const refreshJobs = async () => { if (client) setJobs((await client.downloadJobs()).filter(isModelJob)); };

  const visible = useMemo(() => selectLibrary(models ?? [], query, sort), [models, query, sort]);
  const openJobs = jobs.filter(jobIsOpen);
  const settledJobs = jobs.filter((job) => !jobIsOpen(job));
  const hardware = defaults?.hardware ?? null;
  const tokenMissing = token?.source === 'none';

  const editing = configuring ? models?.find((model) => model.id === configuring) : undefined;
  if (client && editing) {
    return <ModelSettings client={client} model={editing} kind={settings?.kinds[editing.id] ?? modelKindFor(editing.id)}
      profile={settings?.models[editing.id]} defaults={defaults} models={models ?? []} hostName={hostName}
      onSaved={(saved) => setSettings((current) => current ? { ...current, models: saved } : current)}
      onClose={() => setConfiguring(null)} />;
  }

  function removeModel(model: HostModel) {
    const name = friendlyName(model.id);
    Alert.alert(`Delete ${name}?`, deleteWarning(model, hostName), [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Delete', style: 'destructive', onPress: () => void run(model.id, async () => {
        await client!.removeModel(model.id);
        await loadLibrary();
        void client!.bundles().then(setBundles, () => undefined);
        onChanged();
      }, `${name} was deleted from ${hostName}.`) },
    ]);
  }

  function modelCard(model: HostModel) {
    const { repo } = modelName(model);
    const modelEngineId = modelEngine(model);
    const external = isExternalModel(model);
    const tags = capabilityTags(model);
    const configured = profileCount(settings?.models[model.id]);
    return <View key={model.id} style={styles.card}>
      <Text style={styles.body}>{friendlyName(model.id)}</Text>
      <Text style={styles.listMeta}>{[
        engineLabel(modelEngineId), repo, model.size_bytes != null ? formatBytes(model.size_bytes) : '',
        external ? `${model.library_label ?? 'external'} folder` : '', ...tags,
      ].filter(Boolean).join(' · ')}</Text>
      {canManage ? <View style={styles.row}>
        <Action small label={configured ? `Configured · ${configured}` : 'Configure'} quiet disabled={busy !== null}
          // The saved settings are read again first: the desktop app may have changed them since this list was loaded.
          onPress={() => void run(`configure:${model.id}`, async () => {
            setSettings(await client!.modelSettings());
            setConfiguring(model.id);
          })} />
        {isRemoteModel(model) ? null
          : <Action small label={busy === model.id ? 'Deleting…' : 'Delete'} quiet danger disabled={busy !== null} onPress={() => removeModel(model)} />}
      </View> : null}
    </View>;
  }

  const library = models === null ? (error ? null : <Busy label={`Loading models on ${hostName}…`} />) : <>
    {models.length ? <>
      <TextInput accessibilityLabel="Filter models" placeholder="Filter by name, folder, or projector"
        autoCapitalize="none" autoCorrect={false} style={styles.input} value={query} onChangeText={setQuery} />
      <View accessibilityRole="radiogroup" accessibilityLabel="Sort models" style={styles.segment}>
        {LIBRARY_SORTS.map(([id, label]) => <Pressable key={id} accessibilityRole="radio" accessibilityState={{ checked: sort === id }}
          style={[styles.segmentItem, sort === id && styles.segmentOn]} onPress={() => setSort(id)}>
          <Text style={[styles.segmentText, sort === id && styles.segmentTextOn]}>{label}</Text>
        </Pressable>)}
      </View>
      <Text style={styles.listMeta}>
        {query.trim() ? `${visible.length} of ${models.length}` : `${models.length} model${models.length === 1 ? '' : 's'}`}
        {` · ${formatBytes(libraryDiskBytes(models))} on disk`}
      </Text>
    </> : <View style={styles.card}>
      <Text style={styles.body}>Nothing installed yet.</Text>
      {canManage ? <Action label="Download a model" onPress={() => setTab('recommended')} /> : null}
    </View>}
    {models.length && !visible.length ? <Text style={styles.body}>No models match “{query.trim()}”.</Text> : null}
    {visible.map(modelCard)}
    {canManage && models.length ? <Text style={styles.listMeta}>
      Deleting a model removes its files from {hostName}, including files in folders you added.</Text> : null}
  </>;

  const jobCard = (job: DownloadJob, title = jobTitle(job)) => {
    const active = jobIsOpen(job);
    const id = `job:${job.id}`;
    return <View key={job.id} style={{ gap: 6 }}>
      <Text style={styles.body}>{title}</Text>
      {active ? <View accessibilityRole="progressbar" accessibilityValue={{ min: 0, max: 100, now: jobPercent(job) }} style={styles.track}>
        <View style={[styles.trackFill, { width: `${jobPercent(job)}%` }]} />
      </View> : null}
      <Text selectable style={[styles.listMeta, job.status === 'failed' && { color: palette.danger }]}>
        {jobStatus(job, formatBytes)}{active && job.status !== 'paused' && job.error ? ` · ${job.error}` : ''}</Text>
      <View style={styles.row}>
        {job.status === 'downloading' ? <Action small label="Pause" quiet disabled={busy === id}
          onPress={() => void run(id, async () => { await client!.pauseDownload(job.id); await refreshJobs(); })} /> : null}
        {job.status === 'paused' || job.status === 'failed' ? <Action small label={job.status === 'failed' ? 'Retry' : 'Resume'} quiet disabled={busy === id}
          onPress={() => void run(id, async () => { await client!.resumeDownload(job.id); setupsOpen.current = true; await refreshJobs(); })} /> : null}
        {active ? <Action small label="Cancel" quiet danger disabled={busy === id}
          onPress={() => void run(id, async () => { await client!.cancelDownload(job.id); await refreshJobs(); })} />
          : held.has(job.id) ? null : <Action small label="Dismiss" quiet disabled={busy === id}
            onPress={() => void run(id, async () => { await client!.dismissDownload(job.id); await refreshJobs(); })} />}
      </View>
    </View>;
  };

  const queue = jobs.length ? <View style={styles.card}>
    <Text accessibilityRole="header" style={[styles.body, { fontWeight: '600' }]}>
      Download queue{openJobs.length ? ` · ${openJobs.length} in progress` : ''}</Text>
    {downloadGroups([...openJobs, ...settledJobs]).map(group => {
      if (group.length === 1) return jobCard(group[0], transferTitle(group));
      const id = group[0].download_group!;
      return <View style={styles.field} key={id}>
        <Action small quiet label={transferLabel(group) + (group.some(j => j.status === 'failed') ? ' · Failed' : '')}
          onPress={() => expandGroup(expandedGroup === id ? '' : id)} />
        {expandedGroup === id ? group.map((job) => jobCard(job)) : null}
      </View>;
    })}
    {settledJobs.length > 1 && !held.size ? <Action small label="Clear finished" quiet disabled={busy !== null}
      onPress={() => void run('clear', async () => { await client!.clearFinishedDownloads(); await refreshJobs(); })} /> : null}
  </View> : null;

  const tokenNote = (gated: boolean | undefined) => gated && tokenMissing
    ? <Text style={styles.listMeta}>Gated on Hugging Face. Accept its terms there, then add a token below.</Text> : null;

  function repoCard(card: RepoCard) {
    const { entry, categories } = card;
    const id = `rec:${categories.join('+')}:${entry.id}`;
    const request = setupRequest(card);
    const file = entry.files?.[0]?.split('/').at(-1);
    const installed = !!file && !!models?.some((model) => model.repo_id === entry.repo_id && modelName(model).name === modelName({ id: file }).name);
    return <View key={id} style={styles.card}>
      <Text style={styles.listMeta}>{categories.map((category) => CATEGORY_LABELS[category]).join(' and ')}</Text>
      <Text style={styles.body}>{entry.label}</Text>
      <Text style={styles.listMeta}>{[entry.quant, entry.bytes ? formatBytes(entry.bytes) : '', installed ? 'Installed' : ''].filter(Boolean).join(' · ') ||
        CATEGORY_BLURBS[categories[0]]}</Text>
      {entry.summary ? <Text style={styles.listMeta}>{entry.summary}</Text> : null}
      {entry.unresolved ? <Text style={styles.listMeta}>{entry.unresolved}</Text> : null}
      {entry.substituted ? <Text style={styles.listMeta}>{entry.substituted}</Text> : null}
      {entry.tight ? <Text style={styles.listMeta}>Nothing fits the host’s memory comfortably; this is the smallest build.</Text> : null}
      {entry.runtime_build ? <Text style={styles.listMeta}>Builds {entry.runtime_build.label} automatically.</Text> : null}
      {tokenNote(entry.gated)}
      <Action small label={busy === id ? 'Starting…' : installed ? 'Install again' : 'Install'} quiet={installed} disabled={busy !== null || !!entry.unresolved || !request.works.length || (entry.gated && tokenMissing)}
        onPress={() => void run(id, async () => { await client!.startSetup(request); setupsOpen.current = true; await refreshJobs(); }, queued(entry.label))} />
    </View>;
  }

  async function installBundle(bundle: Bundle, picked: Record<number, string>, label: string) {
    await client!.queueBundle(Object.keys(picked).length ? { bundle: resolveBundle(bundle, picked) } : { id: bundle.id });
    await refreshJobs();
    setNotice(queued(label));
  }

  /** A licensed model is installed only once its agreement has been accepted on the host. */
  function startBundle(bundle: Bundle, picked: Record<number, string>, id: string) {
    if (bundle.gated && tokenMissing) {
      setError(`${bundle.label} includes a file from a gated repository. Accept its terms on Hugging Face and save an access token below first.`);
      return;
    }
    const consent = bundle.consent;
    if (!bundle.requires_license_acceptance || !consent || consent.accepted) {
      void run(id, () => installBundle(bundle, picked, bundle.label));
      return;
    }
    Alert.alert('License required', consent.summary, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Read the terms', onPress: () => void Linking.openURL(consent.url).catch(() => undefined) },
      { text: 'Agree and install', onPress: () => void run(id, async () => {
        await client!.acceptBundleLicense(bundle.id);
        setBundles((current) => current?.map((entry) => entry.id === bundle.id && entry.consent
          ? { ...entry, consent: { ...entry.consent, accepted: true } } : entry) ?? null);
        await installBundle(bundle, picked, bundle.label);
      }) },
    ], { cancelable: true });
  }

  function bundleRecommendation(category: 'image' | 'video', entry: BundleRecommendation) {
    const parts = entry.parts?.length ? entry.parts
      : entry.bundle_id ? [{ bundle_id: entry.bundle_id, role: '', label: entry.label, variant: entry.variant }] : [];
    return <View key={category} style={styles.card}>
      <Text style={styles.listMeta}>{CATEGORY_LABELS[category]}</Text>
      <Text style={styles.body}>{entry.label}</Text>
      <Text style={styles.listMeta}>{entry.summary || CATEGORY_BLURBS[category]}</Text>
      {entry.unresolved ? <Text style={styles.listMeta}>{entry.unresolved}</Text> : null}
      {parts.length > 1 ? <Text style={styles.listMeta}>
        Two models: one makes clips from text, the other animates a picture you supply. Install either or both.</Text> : null}
      {entry.gated && tokenMissing ? <Text style={styles.listMeta}>
        Includes gated Hugging Face files. Accept their terms there, then add a token below.</Text> : null}
      <View style={styles.row}>
        {parts.map((part) => {
          const id = `rec:${category}:${part.bundle_id}`;
          const bundle = bundles?.find((candidate) => candidate.id === part.bundle_id);
          const picked = bundle ? variantChoices(bundle, part.variant ?? entry.variant) : {};
          const installed = !!bundle && variantInstalled(bundles ?? [], models ?? [], bundle, picked);
          return <Action small key={id} label={installed ? `${part.role || 'Model'} installed` : parts.length > 1 ? `Install ${part.role}` : 'Install'}
            disabled={busy !== null || !!entry.unresolved || !bundle || installed || (entry.gated && tokenMissing)}
            onPress={() => startBundle(bundle!, picked, id)} />;
        })}
      </View>
    </View>;
  }

  const tokenCard = token ? <View style={styles.card}>
    <Text style={[styles.body, { fontWeight: '600' }]}>Hugging Face access token</Text>
    <Text style={styles.listMeta}>{token.source === 'environment' ? `${hostName} uses HF_TOKEN from its environment.`
      : token.source === 'stored' ? `A token is saved on ${hostName}. Paste a new one to replace it.`
        : `Gated models need a token. It is sent to ${hostName} and kept there, not on this phone.`}</Text>
    {token.source === 'environment' ? null : <>
      <TextInput accessibilityLabel="Hugging Face access token" secureTextEntry autoCapitalize="none" autoCorrect={false}
        placeholder="hf_…" style={styles.input} value={tokenDraft} onChangeText={setTokenDraft} />
      <View style={styles.row}>
        <Action small label="Save token" disabled={busy !== null || !tokenDraft.trim()} onPress={() => void run('token', async () => {
          await client!.saveHubToken(tokenDraft.trim());
          setTokenDraft('');
          setToken(await client!.hubToken());
        }, `The token was saved on ${hostName}.`)} />
        {token.source === 'stored' ? <Action small label="Remove token" quiet danger disabled={busy !== null} onPress={() => Alert.alert(
          'Remove the token?', `${hostName} can no longer download gated models until a new one is saved.`, [
            { text: 'Cancel', style: 'cancel' },
            { text: 'Remove', style: 'destructive', onPress: () => void run('token', async () => {
              await client!.clearHubToken();
              setToken(await client!.hubToken());
            }) },
          ])} /> : null}
      </View>
    </>}
  </View> : null;

  const recommended = !recommendations ? (error ? null : <Busy label={`Asking ${hostName} what it recommends…`} />) : <>
    <Text style={styles.listMeta}>
      {recommendations.tier_gb != null
        ? `Chosen for ${hostName}: sized for ${recommendations.tier_gb} GB of ${recommendations.memory_source === 'vram' ? 'video' : 'system'} memory.`
        : recommendations.reason ?? `${hostName} has nothing to recommend.`}
    </Text>
    {repoCards(recommendations).map(repoCard)}
    {(['image', 'video'] as const).map((category) => {
      const entry = recommendations.categories[category];
      return entry ? bundleRecommendation(category, entry) : null;
    })}
    {recommendations.voice ? [recommendations.voice, ...recommendations.voice.alternatives ?? []].map((stack, index) => {
      const license = stack.license;
      const needsConsent = license?.requires_acceptance && !license.accepted;
      return <View key={index} style={styles.card}>
        <Text style={styles.body}>{stack.label || 'Voice'}</Text>
        <Text style={styles.listMeta}>{stack.summary}</Text>
        {license && needsConsent ? <>
          <Text style={styles.label}>{license.name}</Text>
          <Text selectable style={styles.listMeta}>{license.summary}</Text>
          {license.urls?.filter(url => url.startsWith('https://')).map(url => <Action small key={url} quiet label={url}
            onPress={() => void Linking.openURL(url).catch(cause => setError(describe(cause)))} />)}
          <Action label="Accept license terms" disabled={!!busy} onPress={() => Alert.alert('Accept ' + license.name + '?',
            'This records acceptance on ' + hostName + '.', [{ text: 'Cancel', style: 'cancel' }, { text: 'Accept',
              onPress: () => void run('license', async () => {
                await client!.acceptFish(license.id, license.version);
                setRecommendations(await client!.recommendations());
              }) }])} />
        </> : null}
        {stack.models?.filter(m => ['fish-mlx', 'streaming-asr', 'vllm-omni'].includes(m.kind)).map(m =>
          <View key={m.repo_id} style={styles.field}>
            <Text style={styles.listMeta}>{m.summary}</Text>
            <Action small label={'Download ' + m.label} disabled={!!busy || (needsConsent && m.kind !== 'streaming-asr')}
              onPress={() => void run(m.repo_id, async () => {
                await client!.queueSpeech(m.repo_id, m.kind);
                await refreshJobs();
              }, queued(m.label))} />
          </View>)}
      </View>;
    }) : null}
    {tokenCard}
  </>;

  function toggleRepo(repo: HubModel) {
    if (expanded === repo.id) return setExpanded(null);
    setExpanded(repo.id);
    if (opened[repo.id] && !('loading' in opened[repo.id])) return;
    setOpened((current) => ({ ...current, [repo.id]: { loading: true } }));
    const files = engine === 'llama.cpp' || engine === 'whisper.cpp' ? client!.hubFiles(repo.id, engine) : Promise.resolve(null);
    Promise.all([files, client!.modelTrust(repo.id)]).then(([list, trust]) => {
      setOpened((current) => ({ ...current, [repo.id]: { files: list, trust } }));
    }, (cause: unknown) => {
      setOpened(({ [repo.id]: _failed, ...rest }) => rest);
      setExpanded((current) => current === repo.id ? null : current);
      setError(describe(cause));
    });
  }

  /** Gated and remote-code repositories are confirmed before anything is fetched, as on the desktop. */
  function download(repo: string, trust: ModelTrust, id: string, what: string, action: () => Promise<unknown>) {
    if (trust.gated && tokenMissing) {
      setError('This model is gated on Hugging Face. Save an access token below first.');
      return;
    }
    const start = () => void run(id, async () => { await action(); await refreshJobs(); }, queued(what));
    if (!trust.requires_acknowledgement) return start();
    Alert.alert(`Download from ${repo}?`, [
      trust.license ? `License: ${trust.license}.` : '',
      trust.remote_code ? 'This repository includes non-GGUF artifacts (Transformers / Python). You are downloading weights only; do not execute untrusted code from the Hub.' : '',
      trust.gated ? 'This model is gated: its license must be accepted on its Hugging Face page.' : '',
    ].filter(Boolean).join('\n\n'), [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Open the page', onPress: () => void Linking.openURL(`https://huggingface.co/${repo}`).catch(() => undefined) },
      { text: 'I understand, download', onPress: start },
    ], { cancelable: true });
  }

  function quantRow(repo: HubModel, trust: ModelTrust, quant: Quant, preferred: string | null) {
    const id = `get:${repo.id}/${quant.key}`;
    const installed = models?.some((model) => model.repo_id === repo.id && modelName(model).name === quant.name);
    const verdict = quant.projector ? '' : FIT_LABELS[fit(quant.size, hardware)];
    return <View key={quant.key} style={{ gap: 4 }}>
      <Text style={styles.body}>{quant.name}</Text>
      <Text style={styles.listMeta}>{[
        quant.size != null ? formatBytes(quant.size) : '', quant.files.length > 1 ? `${quant.files.length} files` : '',
        quant.files.some((file) => file.path === preferred) ? 'Suggested' : '', quant.projector ? 'Adds image input' : '', verdict,
        installed ? 'Installed' : '',
      ].filter(Boolean).join(' · ')}</Text>
      <Action small label={busy === id ? 'Queuing…' : installed ? 'Download again' : quant.projector ? 'Add capability' : 'Download'}
        quiet={installed} disabled={busy !== null}
        onPress={() => download(repo.id, trust, id, quant.name, async () => {
          const group = quant.files.length > 1 ? downloadGroupId() : undefined;
          for (const file of quant.files) {
            await client!.queueModelDownload(repo.id, file.path, engine === 'whisper.cpp' ? 'whisper.cpp' : 'llama.cpp', group);
          }
        })} />
    </View>;
  }

  function hubCard(repo: HubModel) {
    const state = expanded === repo.id ? opened[repo.id] : undefined;
    return <View key={repo.id} style={styles.card}>
      <Pressable accessibilityRole="button" accessibilityState={{ expanded: !!state }} onPress={() => toggleRepo(repo)} style={{ gap: 4 }}>
        <Text style={styles.body}>{modelTitle(repo.id)}</Text>
        <Text style={styles.listMeta}>{[
          repo.id,
          `${repo.downloads.toLocaleString()} downloads`, `${repo.likes.toLocaleString()} likes`,
          repo.last_modified ? `updated ${repo.last_modified.slice(0, 10)}` : '', repo.gated ? 'Token required' : '',
          repo.preferred_quantizer ? 'Unsloth preferred' : '',
        ].filter(Boolean).join(' · ')}</Text>
      </Pressable>
      {!state ? null : 'loading' in state ? <Busy inline label="Loading files…" /> : <>
        {state.trust.license ? <Text style={styles.listMeta}>License: {state.trust.license}</Text> : null}
        {state.files ? (state.files.data.length
          ? groupQuants(state.files.data).map((quant) => quantRow(repo, state.trust, quant, state.files!.preferred_filename))
          : <Text style={styles.listMeta}>No {engine === 'whisper.cpp' ? 'Whisper' : 'GGUF'} files found in this repo.</Text>)
          : <>
            <Text style={styles.body}>Full model snapshot</Text>
            <Action small label={busy === `get:${repo.id}` ? 'Queuing…' : 'Download'} disabled={busy !== null}
              onPress={() => download(repo.id, state.trust, `get:${repo.id}`, repo.id,
                () => engine === 'fish-mlx' || engine === 'vllm-omni' || engine === 'streaming-asr'
                  ? client!.queueSpeech(repo.id, engine) : client!.queueSnapshot(repo.id, engine === 'mlx-vlm' ? 'mlx-vlm' : 'mlx-lm'))} />
          </>}
      </>}
    </View>;
  }

  function bundleCard(bundle: Bundle) {
    const picked = choices[bundle.id] ?? {};
    const resolved = resolveBundle(bundle, picked);
    const bytes = bundleBytes(resolved);
    const resident = resolved.components.find((component) => component.role === 'diffusion')?.approx_bytes ?? bytes;
    const id = `bundle:${bundle.id}`;
    return <View key={bundle.id} style={styles.card}>
      <Text style={styles.body}>{bundle.label}</Text>
      <Text style={styles.listMeta}>{[
        bundle.modality === 'video' ? (bundle.supports_init_image ? 'Image to video' : 'Text to video') : 'Images',
        bytes ? `about ${formatBytes(bytes)}` : '', bytes ? FIT_LABELS[fit(bytes, hardware, resident)] : '',
        bundle.installed ? 'Installed' : '', bundle.gated ? 'Token required' : '',
        bundle.requires_license_acceptance ? (bundle.consent?.accepted ? 'License accepted' : 'License required') : '',
      ].filter(Boolean).join(' · ')}</Text>
      <Text style={styles.listMeta}>{bundle.summary}</Text>
      {bundle.components.map((component, index) => component.variants?.length ? <Pressable key={index} accessibilityRole="button"
        accessibilityLabel={`${component.role} size: ${picked[index] ?? 'default'}`} style={[styles.input, styles.row, { justifyContent: 'space-between' }]}
        onPress={() => setVariantPicker({ bundle, index })}>
        <Text style={[styles.listText, { textTransform: 'capitalize' }]}>{component.role}</Text>
        <Text style={styles.listMeta}>{picked[index] ?? 'Default size'}</Text><Glyph icon={ChevronDown} size={14} />
      </Pressable> : null)}
      <Action small label={busy === id ? 'Queuing…' : bundle.installed ? 'Install again' : 'Install'} quiet={bundle.installed}
        disabled={busy !== null} onPress={() => startBundle(bundle, picked, id)} />
    </View>;
  }

  const engines = discoverEngines(hardware, defaults?.settings?.voice_enabled);
  const shownBundles = (bundles ?? []).filter((bundle) => allBundles || bundle.featured || bundle.installed);
  const results = found?.key === searchKey ? found.results : null;
  const discover = <>
    <ScrollView horizontal showsHorizontalScrollIndicator={false} style={{ marginHorizontal: -16 }}
      contentContainerStyle={[styles.row, { flexWrap: 'nowrap', paddingHorizontal: 16 }]} accessibilityRole="radiogroup" accessibilityLabel="Model type">
      {engines.map(({ id, label }) => <Pressable key={id} accessibilityRole="radio" accessibilityState={{ checked: engine === id }}
        style={[styles.chip, engine === id && styles.chipOn]}
        onPress={() => { setEngine(id); setExpanded(null); setOpened({}); }}>
        <Text style={[styles.chipText, engine === id && { color: palette.accent }]}>{label}</Text>
      </Pressable>)}
    </ScrollView>
    <Text style={styles.listMeta}>{engines.find(({ id }) => id === engine)?.blurb}. Downloads go to {hostName}.</Text>
    {bundlesShown ? <>
      <Text style={styles.listMeta}>{allBundles ? 'Every preconfigured model · installs each required file'
        : 'Recommended models · installs every required file'}</Text>
      {bundles === null ? (error ? null : <Busy label="Loading models…" />) : shownBundles.map(bundleCard)}
      {bundles && bundles.some((bundle) => !bundle.featured && !bundle.installed) ? <Action quiet
        label={allBundles ? 'Show only the recommended models' : `Show all ${bundles.length} preconfigured models`}
        onPress={() => setAllBundles((shown) => !shown)} /> : null}
    </> : <>
      <TextInput accessibilityLabel="Search Hugging Face" placeholder="Model name or author"
        autoCapitalize="none" autoCorrect={false} returnKeyType="search" style={styles.input} value={search} onChangeText={setSearch} />
      {searchError ? <ErrorText message={searchError} /> : results === null ? <Busy inline label={search.trim() ? 'Searching…' : 'Loading suggestions…'} />
        : <Text style={styles.listMeta}>{search.trim() ? `${results.length} result${results.length === 1 ? '' : 's'}` : 'Suggested · popular & recent'}</Text>}
      {results?.map(hubCard)}
      {results && !results.length ? <Text style={styles.body}>No models match. Try a model name or an author.</Text> : null}
    </>}
    {tokenCard}
  </>;

  const picking = variantPicker ? variantPicker.bundle.components[variantPicker.index] : null;
  return <KeyboardScreen onEdgeSwipe={onClose}>
    <Header title={`Models on ${hostName}`} onBack={onClose} />
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {blocked ? <View style={styles.card}><Text style={styles.body}>{blocked}</Text></View>
        : !client || scopes == null ? <Busy label={`Connecting to ${hostName}…`} /> : <>
          {unreachable ? <Text accessibilityLiveRegion="polite" style={styles.listMeta}>
            Can’t reach {hostName}. Showing what was last loaded and trying again. Downloads continue on the host.</Text> : null}
          {canManage ? <View accessibilityRole="tablist" style={styles.segment}>
            {TABS.map(([id, label]) => <Pressable key={id} accessibilityRole="tab" accessibilityState={{ selected: tab === id }}
              style={[styles.segmentItem, tab === id && styles.segmentOn]} onPress={() => { setTab(id); setError(''); setNotice(''); }}>
              <Text style={[styles.segmentText, tab === id && styles.segmentTextOn]}>{label}</Text>
            </Pressable>)}
          </View> : <View style={styles.card}><Text style={styles.body}>{managementNotice(hostName)}</Text></View>}
          {error ? <ErrorText message={error} /> : null}
          {notice ? <Text accessibilityLiveRegion="polite" style={styles.listMeta}>{notice}</Text> : null}
          {queue}
          {!canManage || tab === 'library' ? library : tab === 'recommended' ? recommended : discover}
        </>}
    </ScrollView>
    <Sheet title={picking ? `${picking.role} size` : ''} visible={variantPicker !== null} onClose={() => setVariantPicker(null)}>
      <ScrollView>
        {picking && variantPicker ? [{ label: '', note: 'Default size', approx_bytes: picking.approx_bytes }, ...picking.variants ?? []].map((variant) => {
          const current = choices[variantPicker.bundle.id]?.[variantPicker.index] ?? '';
          return <Pressable key={variant.label} accessibilityRole="button" accessibilityState={{ selected: current === variant.label }}
            style={[styles.listItem, current === variant.label && styles.listItemOn]} onPress={() => {
              setChoices((all) => {
                const { [variantPicker.index]: _old, ...rest } = all[variantPicker.bundle.id] ?? {};
                return { ...all, [variantPicker.bundle.id]: variant.label ? { ...rest, [variantPicker.index]: variant.label } : rest };
              });
              setVariantPicker(null);
            }}>
            <SelectionMark selected={current === variant.label} />
            <View style={styles.flex}>
              <Text style={styles.listText}>{variant.label || 'Default size'}{variant.approx_bytes ? ` · ${formatBytes(variant.approx_bytes)}` : ''}</Text>
              {variant.label && variant.note ? <Text style={styles.listMeta}>{variant.note}</Text> : null}
            </View>
          </Pressable>;
        }) : null}
      </ScrollView>
    </Sheet>
  </KeyboardScreen>;
}
