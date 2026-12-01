import { useEffect, useState } from 'react';
import { Alert, ScrollView, Text, TextInput, View } from 'react-native';
import type { PairingScope } from '../../../packages/pairing/src/invite.ts';
import { DaemonError, type DownloadJob, type KiwixLibrary, type KnowledgePack, type KnowledgePackLibrary, type WikipediaArchive, type WikipediaLibrary } from './api.ts';
import {
  articleCount, groupKiwixSources, groupPacks, packArchiveItem, packDetail, packLabel, groupWikipediaArchives, jobForArchive, jobIsActive, kiwixSourceLabel, selectKiwixSources,
  selectWikipediaArchives,
} from './knowledge.ts';
import { formatBytes } from './local/huggingface.ts';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, dragDismiss, errorText, IconButton, useStyles } from './ui.tsx';

export type KnowledgeClient = {
  wikipediaLibrary: (refresh?: boolean) => Promise<WikipediaLibrary>;
  installWikipedia: (id: string) => Promise<{ job_id: string; status: string }>;
  removeWikipedia: (id: string) => Promise<{ removed: string }>;
  kiwixLibrary: (refresh?: boolean) => Promise<KiwixLibrary>;
  installKiwix: (id: string) => Promise<{ job_id: string; status: string }>;
  removeKiwix: (id: string) => Promise<{ removed: string }>;
  knowledgePacks: (refresh?: boolean) => Promise<KnowledgePackLibrary>;
  installKnowledgePack: (id: string) => Promise<{ job_id: string; status: string }>;
  removeKnowledgePack: (id: string) => Promise<{ removed: string }>;
  downloadJobs: () => Promise<DownloadJob[]>;
  pauseDownload: (jobId: string) => Promise<unknown>;
  resumeDownload: (jobId: string) => Promise<unknown>;
  cancelDownload: (jobId: string) => Promise<unknown>;
};

type KnowledgeProps = {
  client: KnowledgeClient | null;
  /** `null` while the host is still being verified. */
  scopes: readonly PairingScope[] | null;
  hostName: string;
  /** Set when the paired host could not be reached, so the library is not queried. */
  blocked: string | null;
  onClose: () => void;
};

function percent(job: DownloadJob): number {
  if (!job.total_bytes) return 0;
  return Math.max(0, Math.min(100, Math.round((job.bytes_downloaded / job.total_bytes) * 100)));
}

function accessError(cause: unknown, hostName: string): string {
  return cause instanceof DaemonError && cause.status === 403
    ? `${hostName} refused management access. Pair again and include management to download archives.`
    : errorText(cause);
}

/** Wikipedia archives kept on a paired host. Downloads need management access; lookup itself runs on the host. */
export function Knowledge({ client, scopes, hostName, blocked, onClose }: KnowledgeProps) {
  const styles = useStyles();
  const palette = useTheme();
  const canManage = scopes?.includes('management') === true;
  const [library, setLibrary] = useState<WikipediaLibrary | null>(null);
  const [kiwix, setKiwix] = useState<KiwixLibrary | null>(null);
  const [packs, setPacks] = useState<KnowledgePackLibrary | null>(null);
  const [jobs, setJobs] = useState<DownloadJob[]>([]);
  const [query, setQuery] = useState('');
  const [otherLanguages, setOtherLanguages] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [loadError, setLoadError] = useState('');
  const [actionError, setActionError] = useState('');

  async function load(refresh = false) {
    if (!client || !canManage) return;
    const [nextLibrary, nextJobs, nextKiwix, nextPacks] = await Promise.all([
      client.wikipediaLibrary(refresh), client.downloadJobs(), loadKiwix(client, refresh),
      olderHostHasNone(client.knowledgePacks(refresh)),
    ]);
    setLibrary(nextLibrary);
    setJobs(nextJobs);
    setKiwix(nextKiwix); setPacks(nextPacks?.enabled ? nextPacks : null);
  }

  useEffect(() => {
    if (!client || !canManage) return;
    let active = true;
    const tick = (refresh = false) => {
      void Promise.all([
        client.wikipediaLibrary(refresh), client.downloadJobs(), loadKiwix(client, refresh),
        olderHostHasNone(client.knowledgePacks(refresh)),
      ]).then(([nextLibrary, nextJobs, nextKiwix, nextPacks]) => {
        if (!active) return;
        setLibrary(nextLibrary);
        setJobs(nextJobs);
        setKiwix(nextKiwix); setPacks(nextPacks?.enabled ? nextPacks : null);
        setLoadError('');
      }, (cause: unknown) => {
        if (active) setLoadError(accessError(cause, hostName));
      });
    };
    tick();
    const timer = setInterval(() => tick(), 2000);
    return () => { active = false; clearInterval(timer); };
  }, [client, canManage, hostName]);

  async function run(id: string, action: () => Promise<unknown>) {
    setBusyId(id);
    setActionError('');
    try {
      await action();
      await load();
    } catch (cause) {
      setActionError(accessError(cause, hostName));
    } finally {
      setBusyId(null);
    }
  }

  const packGroups = groupPacks(packs?.packs ?? [], query);
  const imports = packs?.imports ?? [];
  const packRow = (pack: KnowledgePack) => <ArchiveRow key={pack.id} archive={packArchiveItem(pack)} label={packLabel(pack)}
    detail={packDetail(pack)} job={jobForArchive(jobs, pack.id, 'knowledge')} busy={busyId === pack.id}
    onInstall={() => void run(pack.id, () => client!.installKnowledgePack(pack.id))}
    onRemove={() => confirmRemove(packLabel(pack), () => void run(pack.id, () => client!.removeKnowledgePack(pack.id)))}
    onPause={(jobId) => void run(pack.id, () => client!.pauseDownload(jobId))}
    onResume={(jobId) => void run(pack.id, () => client!.resumeDownload(jobId))}
    onCancel={(jobId) => void run(pack.id, () => client!.cancelDownload(jobId))} />;
  const kiwixGroups = groupKiwixSources(kiwix?.categories ?? [], selectKiwixSources(kiwix?.sources ?? [], query, otherLanguages));
  const groups = groupWikipediaArchives(selectWikipediaArchives(library?.archives ?? [], query, otherLanguages));

  return <View style={styles.container}>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back" onPress={onClose} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>Knowledge bases</Text>
    </View>
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      <Text style={styles.section}>Wikipedia</Text>
      {blocked ? <View style={styles.card}><Text style={styles.body}>{blocked}</Text></View> : !client ? <View style={styles.card}>
        <Text style={styles.body}>
          Offline Wikipedia is kept on a paired host. Chat and the agent there look articles up from the archives you download.
          Pair a host with management access to choose them from this phone.
        </Text>
      </View> : scopes == null ? <Busy label={`Checking ${hostName}…`} /> : !canManage ? <View style={styles.card}>
        <Text style={styles.body}>
          Chat and the agent on {hostName} can use Wikipedia archives already installed there.
          Downloading or removing one needs an invite with management access. Pair again from the host and turn management on.
        </Text>
      </View> : <>
        <Text style={styles.listMeta}>Downloads stay on {hostName}. Chat and the agent look articles up by title.</Text>
        <TextInput value={query} onChangeText={setQuery} autoCapitalize="none" autoCorrect={false}
          accessibilityLabel="Search sources and languages" placeholder="Search sources and languages"
          placeholderTextColor={palette.muted} style={styles.input} />
        <Action label={otherLanguages ? 'Show English only' : 'Install other languages'} quiet
          onPress={() => setOtherLanguages((shown) => !shown)} />
        <Action label="Refresh catalog" quiet disabled={busyId != null} onPress={() => void load(true).then(() => setLoadError(''), (cause: unknown) => setLoadError(accessError(cause, hostName)))} />
        {library?.catalog_error ? <Text style={styles.body}>{library.catalog_error}</Text> : null}
        {groups.map((group) => <View key={group.language} style={styles.card}>
          <Text style={styles.body}>{group.languageName}</Text>
          <Text style={styles.listMeta}>{group.language}</Text>
          {group.archives.map((archive) => <ArchiveRow key={archive.id} archive={archive} label={archive.variant_label}
            job={jobForArchive(jobs, archive.id)} busy={busyId === archive.id}
            onInstall={() => void run(archive.id, () => client.installWikipedia(archive.id))}
            onRemove={() => confirmRemove(archive.language_name, () => void run(archive.id, () => client.removeWikipedia(archive.id)))}
            onPause={(jobId) => void run(archive.id, () => client.pauseDownload(jobId))}
            onResume={(jobId) => void run(archive.id, () => client.resumeDownload(jobId))}
            onCancel={(jobId) => void run(archive.id, () => client.cancelDownload(jobId))} />)}
        </View>)}
        {library && groups.length === 0 ? <Text style={styles.body}>No matching Wikipedia archive.</Text> : null}
        {kiwixGroups.length > 0 ? <>
          <Text style={styles.section}>More sources</Text>
          <Text style={styles.listMeta}>
            Dictionaries, guides, textbooks, Q&A sites and manuals. Results name their source, snapshot date and licence.
          </Text>
          {kiwix?.catalog_error ? <Text style={styles.body}>{kiwix.catalog_error}</Text> : null}
        </> : null}
        {kiwixGroups.map((group) => <View key={group.key} style={styles.card}>
          <Text style={styles.body}>{group.label}</Text>
          {group.sources.map((source) => <ArchiveRow key={source.id} archive={source} label={kiwixSourceLabel(source)}
            detail={source.license ? `Licence: ${source.license}` : null}
            job={jobForArchive(jobs, source.id, 'knowledge')} busy={busyId === source.id}
            onInstall={() => void run(source.id, () => client.installKiwix(source.id))}
            onRemove={() => confirmRemove(kiwixSourceLabel(source), () => void run(source.id, () => client.removeKiwix(source.id)))}
            onPause={(jobId) => void run(source.id, () => client.pauseDownload(jobId))}
            onResume={(jobId) => void run(source.id, () => client.resumeDownload(jobId))}
            onCancel={(jobId) => void run(source.id, () => client.cancelDownload(jobId))} />)}
        </View>)}
        {packs ? <>
          <Text style={styles.section}>Knowledge packs</Text>
          <Text style={styles.listMeta}>
            {packs.registry_url
              ? 'Documents, tables and facts the model can query exactly. Results name their source, snapshot date and licence.'
              : `No pack registry is set on ${hostName}. Set its address in Manage → Knowledge bases on the host.`}
          </Text>
          {packs.registry_error ? <Text style={styles.body}>{packs.registry_error}</Text> : null}
        </> : null}
        {packGroups.map((group) => <View key={group.key} style={styles.card}>
          <Text style={styles.body}>{group.label}</Text>
          {group.packs.map(packRow)}
        </View>)}
        {imports.length > 0 ? <View style={styles.card}>
          <Text style={styles.body}>Imported on the host</Text>
          {imports.map(packRow)}
        </View> : null}
      </>}
      {actionError || loadError ? <Text selectable accessibilityRole="alert" style={styles.error}>{actionError || loadError}</Text> : null}
    </ScrollView>
  </View>;
}

/** A host older than the Kiwix endpoints answers 404: show Wikipedia alone. */
function loadKiwix(client: KnowledgeClient, refresh: boolean): Promise<KiwixLibrary | null> {
  return olderHostHasNone(client.kiwixLibrary(refresh));
}

function olderHostHasNone<T>(loading: Promise<T>): Promise<T | null> {
  return loading.catch((cause: unknown) => {
    if (cause instanceof DaemonError && cause.status === 404) return null;
    throw cause;
  });
}

type ArchiveItem = Pick<WikipediaArchive, 'article_count' | 'size_bytes' | 'filename' | 'snapshot' | 'in_catalog'> & {
  installed: Pick<NonNullable<WikipediaArchive['installed']>, 'filename' | 'snapshot' | 'bytes'> | null;
};

function confirmRemove(name: string, onRemove: () => void) {
  Alert.alert(`Remove ${name}?`, 'The archive is deleted from the host. Chat and the agent can no longer look it up.', [
    { text: 'Keep', style: 'cancel' },
    { text: 'Remove', style: 'destructive', onPress: onRemove },
  ]);
}

function ArchiveRow({ archive, label, detail, job, busy, onInstall, onRemove, onPause, onResume, onCancel }: {
  archive: ArchiveItem; label: string; detail?: string | null; job: DownloadJob | null; busy: boolean;
  onInstall: () => void; onRemove: () => void;
  onPause: (jobId: string) => void; onResume: (jobId: string) => void; onCancel: (jobId: string) => void;
}) {
  const styles = useStyles();
  const installed = archive.installed;
  const update = installed != null && archive.in_catalog && installed.filename !== archive.filename;
  const active = jobIsActive(job);
  const count = articleCount(archive.article_count);
  const size = formatBytes(installed?.bytes ?? archive.size_bytes);
  const snapshot = installed?.snapshot || archive.snapshot;
  const note = job && (job.status === 'pending' || job.status === 'downloading') && job.error ? job.error : null;
  const progress = job?.status === 'paused' ? 'Paused'
    : job?.status === 'pending' ? 'Waiting in queue'
    : job ? `Downloading ${formatBytes(job.bytes_downloaded)}${job.total_bytes ? ` of ${formatBytes(job.total_bytes)}` : ''}` : '';
  return <View style={{ gap: 6 }}>
    <Text style={styles.body}>{label}</Text>
    <Text style={styles.listMeta}>
      {[snapshot, count, size].filter(Boolean).join(' · ')}
      {update ? ' · Update available' : ''}{installed && !update ? ' · Installed' : ''}
    </Text>
    {detail ? <Text style={styles.listMeta}>{detail}</Text> : null}
    {update && installed ? <Text style={styles.listMeta}>Installed snapshot {installed.snapshot}</Text> : null}
    {active && job ? <>
      <View accessibilityRole="progressbar" style={styles.track}>
        <View style={[styles.trackFill, { width: `${percent(job)}%` }]} />
      </View>
      <Text style={styles.listMeta}>{progress}{note ? ` · ${note}` : ''}</Text>
      <View style={styles.row}>
        {job.status === 'paused'
          ? <Action label="Resume" quiet disabled={busy} onPress={() => onResume(job.id)} />
          : <Action label="Pause" quiet disabled={busy || job.status === 'pending'} onPress={() => onPause(job.id)} />}
        <Action label="Cancel" quiet disabled={busy} onPress={() => onCancel(job.id)} />
      </View>
    </> : null}
    {job?.status === 'failed' && job.error ? <Text selectable style={styles.error}>{job.error}</Text> : null}
    {!active ? <View style={styles.row}>
      {archive.in_catalog && (!installed || update)
        ? <Action label={update ? 'Update' : 'Download'} disabled={busy} onPress={onInstall} /> : null}
      {installed ? <Action label="Remove" quiet danger disabled={busy} onPress={onRemove} /> : null}
    </View> : null}
  </View>;
}
