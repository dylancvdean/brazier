import { useEffect, useState } from 'react';
import { Alert, ScrollView, Text, TextInput, View } from 'react-native';
import type { PairingScope } from '../../../packages/pairing/src/invite.ts';
import { DaemonError, type DownloadJob, type WikipediaArchive, type WikipediaLibrary } from './api.ts';
import { articleCount, groupWikipediaArchives, jobForArchive, jobIsActive, selectWikipediaArchives } from './knowledge.ts';
import { formatBytes } from './local/huggingface.ts';
import { useTheme } from './theme.ts';
import { Action, dragDismiss, errorText, IconButton, useStyles } from './ui.tsx';

export type KnowledgeClient = {
  wikipediaLibrary: (refresh?: boolean) => Promise<WikipediaLibrary>;
  installWikipedia: (id: string) => Promise<{ job_id: string; status: string }>;
  removeWikipedia: (id: string) => Promise<{ removed: string }>;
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
  const [jobs, setJobs] = useState<DownloadJob[]>([]);
  const [query, setQuery] = useState('');
  const [busyId, setBusyId] = useState<string | null>(null);
  const [loadError, setLoadError] = useState('');
  const [actionError, setActionError] = useState('');

  async function load(refresh = false) {
    if (!client || !canManage) return;
    const [nextLibrary, nextJobs] = await Promise.all([client.wikipediaLibrary(refresh), client.downloadJobs()]);
    setLibrary(nextLibrary);
    setJobs(nextJobs);
  }

  useEffect(() => {
    if (!client || !canManage) return;
    let active = true;
    const tick = (refresh = false) => {
      void Promise.all([client.wikipediaLibrary(refresh), client.downloadJobs()]).then(([nextLibrary, nextJobs]) => {
        if (!active) return;
        setLibrary(nextLibrary);
        setJobs(nextJobs);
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

  const groups = groupWikipediaArchives(selectWikipediaArchives(library?.archives ?? [], query));

  return <View style={styles.container}>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back" onPress={onClose} />
      <Text style={styles.topTitle}>Knowledge bases</Text>
    </View>
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      <Text style={styles.section}>Wikipedia</Text>
      {blocked ? <View style={styles.card}><Text style={styles.body}>{blocked}</Text></View> : !client ? <View style={styles.card}>
        <Text style={styles.body}>
          Offline Wikipedia is kept on a paired host. Chat and the agent there look articles up from the archives you download.
          Pair a host with management access to choose them from this phone.
        </Text>
      </View> : scopes == null ? <Text style={styles.body}>Checking {hostName}…</Text> : !canManage ? <View style={styles.card}>
        <Text style={styles.body}>
          Chat and the agent on {hostName} can use Wikipedia archives already installed there.
          Downloading or removing one needs an invite with management access. Pair again from the host and turn management on.
        </Text>
      </View> : <>
        <Text style={styles.listMeta}>Downloads stay on {hostName}. Chat and the agent look articles up by title.</Text>
        <TextInput value={query} onChangeText={setQuery} autoCapitalize="none" autoCorrect={false}
          accessibilityLabel="Search Wikipedia languages" placeholder="Search languages"
          placeholderTextColor={palette.muted} style={styles.input} />
        <Action label="Refresh catalog" quiet disabled={busyId != null} onPress={() => void load(true).then(() => setLoadError(''), (cause: unknown) => setLoadError(accessError(cause, hostName)))} />
        {library?.catalog_error ? <Text style={styles.body}>{library.catalog_error}</Text> : null}
        {groups.map((group) => <View key={group.language} style={styles.card}>
          <Text style={styles.body}>{group.languageName}</Text>
          <Text style={styles.listMeta}>{group.language}</Text>
          {group.archives.map((archive) => <ArchiveRow key={archive.id} archive={archive}
            job={jobForArchive(jobs, archive.id)} busy={busyId === archive.id}
            onInstall={() => void run(archive.id, () => client.installWikipedia(archive.id))}
            onRemove={() => confirmRemove(archive, () => void run(archive.id, () => client.removeWikipedia(archive.id)))}
            onPause={(jobId) => void run(archive.id, () => client.pauseDownload(jobId))}
            onResume={(jobId) => void run(archive.id, () => client.resumeDownload(jobId))}
            onCancel={(jobId) => void run(archive.id, () => client.cancelDownload(jobId))} />)}
        </View>)}
        {library && groups.length === 0 ? <Text style={styles.body}>No matching Wikipedia archive.</Text> : null}
      </>}
      {actionError || loadError ? <Text accessibilityRole="alert" style={styles.error}>{actionError || loadError}</Text> : null}
    </ScrollView>
  </View>;
}

function confirmRemove(archive: WikipediaArchive, onRemove: () => void) {
  Alert.alert(`Remove ${archive.language_name}?`, 'The archive is deleted from the host. Chat and the agent can no longer look it up.', [
    { text: 'Keep', style: 'cancel' },
    { text: 'Remove', style: 'destructive', onPress: onRemove },
  ]);
}

function ArchiveRow({ archive, job, busy, onInstall, onRemove, onPause, onResume, onCancel }: {
  archive: WikipediaArchive; job: DownloadJob | null; busy: boolean;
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
    <Text style={styles.body}>{archive.variant_label}</Text>
    <Text style={styles.listMeta}>
      {[snapshot, count, size].filter(Boolean).join(' · ')}
      {update ? ' · Update available' : ''}{installed && !update ? ' · Installed' : ''}
    </Text>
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
    {job?.status === 'failed' && job.error ? <Text style={styles.error}>{job.error}</Text> : null}
    {!active ? <View style={styles.row}>
      {archive.in_catalog && (!installed || update)
        ? <Action label={update ? 'Update' : 'Download'} disabled={busy} onPress={onInstall} /> : null}
      {installed ? <Action label="Remove" quiet danger disabled={busy} onPress={onRemove} /> : null}
    </View> : null}
  </View>;
}
