import { Bot, ChevronRight, Download, Library, MessageCircle, Orbit, Sparkles, WifiOff, X } from 'lucide-react-native';
import { downloadGroups, isModelJob, jobIsOpen, transferLabel } from './hostModels.ts';
import type { AudioFeatures } from './voice.ts';
import { fetch } from 'expo/fetch';
import { Agent, AgentUnavailable } from './Agent.tsx';
import { useEffect, useMemo, useRef, useState } from 'react';
import { withReconnect } from './reconnect.ts';
import { Alert, Appearance, AppState, BackHandler, Image, Linking, Pressable, ScrollView, Share, Text, useColorScheme, View } from 'react-native';
import { daemonClient, DaemonError, UnreachableError, type AutomationsOverview, type Credential, type Host } from './api.ts';
import {
  allowCompletionNotice, cancelAllCompletionNotices, consumePendingNotificationTap, onNotificationTap,
  setCompletionNotificationsEnabled, type NotificationTarget,
} from './backgroundWait.ts';
import { notificationDestination, type NotificationScreen } from './backgroundWaitCore.ts';
import { Chat } from './Chat.tsx';
import { hostGenerator, keepMediaFor } from './blobFiles.ts';
import { Generate } from './Generate.tsx';
import { Zots } from './Zots.tsx';
import { HostModels } from './HostModels.tsx';
import { HostSwitch } from './HostSwitch.tsx';
import { conflictingTrust, defaultPreferences, DEVICE_ID, hostId, followHostName, identifyHost, renameHost, unnameHost, userKey, selectHost, type Preferences } from './hosts.ts';
import { WEB_TOOLS } from './local/agent.ts';
import { agentBackend, deviceBackend, deviceEngine, deviceGenerator, interruptedLoadReport, setToolRoundLimit } from './local/device.ts';
import { Knowledge } from './Knowledge.tsx';
import { Licenses } from './Licenses.tsx';
import { Users } from './Users.tsx';
import { Memories } from './Memories.tsx';
import { Models } from './Models.tsx';
import { backStep, type AppView, type ItemRequest } from './navigation.ts';
import { checkLocalNetwork } from './localNetwork';
import { Pairing } from './Pairing.tsx';
import { hostLabel, Settings } from './Settings.tsx';
import {
  deleteHost, emptyIndex, loadHosts, loadPreferences, saveHost, saveIndex, savePreferences, type SavedHosts,
} from './storage.ts';
import { resolvePalette, ThemeContext, useTheme } from './theme.ts';
import { pinCertificate } from './tlsPinning';
import type { Mode, Navigation } from './WorkspaceDrawer.tsx';
import { Glyph, Action, Busy, ErrorText, errorText, KeyboardScreen, Screen, useStyles } from './ui.tsx';

type Access = { message: string; pairAgain: boolean; revoked?: boolean };

/** How long after a failed round of attempts an unreachable host is tried again while the app is open. */
const RETRY_UNREACHABLE_MS = 5_000;

export function App() {
  const system = useColorScheme();
  const [preferences, setPreferences] = useState<Preferences>(defaultPreferences);
  useEffect(() => { void loadPreferences().then(setPreferences); }, []);
  useEffect(() => {
    Appearance.setColorScheme(preferences.theme === 'system' ? null : preferences.theme);
  }, [preferences.theme]);
  useEffect(() => { setToolRoundLimit(preferences.toolRounds ?? null); }, [preferences.toolRounds]);
  // A model load that closed the app last time left a note; offer it once as a report.
  useEffect(() => {
    void interruptedLoadReport().then((report) => {
      if (!report) return;
      Alert.alert(`Brazier closed while loading ${report.model}`,
        'The model may need more memory than this device can give it. You can send the details as a bug report.', [
          { text: 'Share report', onPress: () => void Share.share({ message: report.text }).catch(() => undefined) },
          { text: 'OK', style: 'cancel' },
        ]);
    }).catch(() => undefined);
  }, []);
  const palette = useMemo(() => resolvePalette(preferences.theme, system, preferences.accent), [preferences.theme, system, preferences.accent]);

  return <ThemeContext.Provider value={palette}>
    <Screen>
      <Shell preferences={preferences} onPreferences={(change) => {
        const next = { ...preferences, ...change };
        setPreferences(next);
        void savePreferences(next).catch(() => undefined);
      }} />
    </Screen>
  </ThemeContext.Provider>;
}

function Shell({ preferences, onPreferences }: {
  preferences: Preferences; onPreferences: (change: Partial<Preferences>) => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  useEffect(() => {
    setCompletionNotificationsEnabled(preferences.completionNotificationsEnabled !== false,
      () => onPreferences({ completionNotificationsEnabled: false }));
  }, [preferences.completionNotificationsEnabled, onPreferences]);
  const [saved, setSaved] = useState<SavedHosts>({ index: emptyIndex, credentials: {} });
  const [starting, setStarting] = useState(true);
  const [view, setView] = useState<AppView>('chat');
  const [hostModelsFrom, setHostModelsFrom] = useState<'chat' | 'settings'>('settings');
  function openHostModels(from: 'chat' | 'settings') {
    setHostModelsFrom(from);
    setView('hostModels');
  }
  const [generateOpened, setGenerateOpened] = useState(false);
  const [zotsOpened, setZotsOpened] = useState(false);
  const [automations, setAutomations] = useState<AutomationsOverview | null>(null);
  const [automationsChecked, setAutomationsChecked] = useState(false);
  const [pendingTarget, setPendingTarget] = useState<NotificationTarget | null>(null);
  const [requested, setRequested] = useState<{ screen: NotificationScreen; account: string; id: string; nonce: number } | null>(null);
  const requestNonce = useRef(0);
  const [banner, setBanner] = useState<{ title: string; body: string; target: NotificationTarget } | null>(null);
  // Agent is mounted on first use and then kept, so a running task survives a visit to Chat.
  const [disabledAgentTools, setDisabledAgentTools] = useState<string[]>(WEB_TOOLS);
  const [chatModel, setChatModel] = useState('');
  const [agent, setAgent] = useState<'unopened' | 'shown' | 'hidden'>('unopened');
  const [access, setAccess] = useState<Access | null>(null);
  const [storageError, setStorageError] = useState('');
  const [revision, setRevision] = useState(0);
  // Tagged with the credential it was verified for, so a host switch never renders Chat
  // (and sends the new host's key) before that host's identity is checked.
  const [verified, setVerified] = useState<{ credential: Credential; host: Host } | null>(null);
  const activeId = saved.index.active;
  const onDevice = activeId === DEVICE_ID;
  const credential: Credential | null = activeId ? saved.credentials[activeId] ?? null : null;
  const trustConflict = !!credential && conflictingTrust(credential, saved.credentials);
  const hostBackend = useMemo(() => credential ? daemonClient(fetch, credential) : null, [credential]);
  const generator = useMemo(() => credential ? hostGenerator(credential) : null, [credential]);
  const [modelsRevision, setModelsRevision] = useState(0);

  useEffect(() => {
    setChatModel('');
    setAgent('unopened');
    setDisabledAgentTools(WEB_TOOLS);
  }, [activeId]);

  // A model loaded for "This device" is not kept in memory while a host is in use.
  useEffect(() => {
    if (!onDevice && !starting) void deviceEngine.unload().catch(() => undefined);
  }, [onDevice, starting]);

  const readyHost = !trustConflict && credential && verified?.credential === credential ? verified.host : null;
  const hostReady = !!(readyHost && hostBackend);
  const identity = readyHost?.user ?? saved.index.hosts.find(({ id }) => id === activeId)?.user;
  const account = credential ? hostId(credential) + userKey(identity) : activeId ?? '';
  function requestedFor(screen: NotificationScreen): ItemRequest | null {
    if (!requested || requested.account !== account || requested.screen !== screen) return null;
    const { id, nonce } = requested;
    return { id, nonce, consume: () => setRequested(current => current?.nonce === nonce ? null : current) };
  }

  // Ignore stale navigation in the first render after a host or user change,
  // then forget it so switching back cannot replay an old notification.
  useEffect(() => {
    setRequested(current => current?.account === account ? current : null);
    setBanner(current => current?.target.account === account ? current : null);
  }, [account]);

  const [audio, setAudio] = useState<{ client: typeof hostBackend; features: AudioFeatures }>();
  useEffect(() => {
    if (!hostReady || !hostBackend || !verified?.host.scopes.includes('inference')) return;
    let active = true;
    void hostBackend.audioFeatures().then(features => {
      if (active) setAudio({ client: hostBackend, features });
    }, () => { if (active) setAudio(undefined); });
    return () => { active = false; };
  }, [hostReady, hostBackend, verified, modelsRevision]);

  // The library can change while Chat stays mounted, including while the phone
  // is suspended. Refresh the picker when returning through either back action.
  const wasManagingModels = useRef(false);
  useEffect(() => {
    if (wasManagingModels.current && view !== 'hostModels') setModelsRevision(n => n + 1);
    wasManagingModels.current = view === 'hostModels';
  }, [view]);

  const [downloads, setDownloads] = useState('');
  useEffect(() => {
    setDownloads('');
    if (!hostReady || !verified?.host.scopes.includes('management') || !hostBackend || view !== 'chat') return;
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    let completed: Set<string> | null = null;
    async function check() {
      let next = '';
      if (AppState.currentState === 'active') {
        const jobs = await hostBackend!.downloadJobs().catch(() => null);
        if (!active) return;
        if (jobs) {
          const done = new Set(jobs.filter(j => isModelJob(j) && j.status === 'completed').map(j => j.id));
          if (completed && [...done].some(id => !completed!.has(id))) setModelsRevision(n => n + 1);
          completed = done;
        }
        const groups = downloadGroups((jobs ?? []).filter(j => isModelJob(j) && jobIsOpen(j)));
        if (groups.length) next = transferLabel(groups[0]) + (groups.length > 1 ? ' + ' + (groups.length - 1) : '');
      }
      if (!active) return;
      setDownloads(next);
      timer = setTimeout(check, next ? 4000 : 30000);
    }
    void check();
    return () => { active = false; clearTimeout(timer); };
  }, [view, hostReady, verified, hostBackend]);

  // Reset per-host Zots state only when switching hosts, not when foreground re-verification refreshes `verified`.
  useEffect(() => {
    setAutomations(null);
    setAutomationsChecked(false);
    setZotsOpened(false);
  }, [credential]);

  // Check whether Zots (persistent agents) are enabled on the active paired host.
  useEffect(() => {
    if (!hostReady || !hostBackend) return;
    let active = true;
    const load = () => {
      void hostBackend.automationsOverview().then((overview) => {
        if (active) { setAutomations(overview); setAutomationsChecked(true); }
      }, (error) => {
        if (!active) return;
        // Older hosts or hosts without automations access stay quiet, but keep an already-loaded
        // overview across transient network blips so returning from the app switcher never unmounts Zots.
        if (!(error instanceof UnreachableError)) setAutomations(null);
        setAutomationsChecked(true);
      });
    };
    load();
    const listener = AppState.addEventListener('change', (state) => {
      if (state === 'active') load();
    });
    return () => { active = false; listener.remove(); };
  }, [hostReady, hostBackend, revision]);

  const zotsEnabled = !onDevice && !!credential && automations?.settings.persistent_agent_enabled === true;
  useEffect(() => {
    if (view === 'zots' && (onDevice || (automationsChecked && !zotsEnabled))) {
      setView('chat');
    }
  }, [view, onDevice, automationsChecked, zotsEnabled]);

  // Auto-dismiss in-app foreground completion banner after 6 seconds or when navigating to its destination.
  useEffect(() => {
    if (!banner) return undefined;
    const timer = setTimeout(() => setBanner(null), 6_000);
    return () => clearTimeout(timer);
  }, [banner]);
  useEffect(() => {
    // A Zot can finish while another Zot is on screen. Only dismiss on
    // navigation, so the user still has the chance to tap that banner.
    setBanner(current => current && (current.target.screen === view || (current.target.screen === 'agent' && agent === 'shown'))
      ? null : current);
  }, [view, agent]);

  // Handle notification tap deep-linking (both cold launch pending tap and warm taps).
  useEffect(() => {
    const checkPending = () => {
      void consumePendingNotificationTap().then((target) => {
        if (target) setPendingTarget(target);
      });
    };
    checkPending();
    const unsubscribe = onNotificationTap((target) => setPendingTarget(target));
    const appListener = AppState.addEventListener('change', (state) => {
      if (state === 'active') checkPending();
    });
    return () => { unsubscribe(); appListener.remove(); };
  }, []);

  useEffect(() => {
    if (!pendingTarget || starting) return;
    // A different saved host can be offered even if the selected one is offline.
    if (credential && !readyHost && (!pendingTarget.account || pendingTarget.account.split(':')[0] === activeId)) return;
    const destination = notificationDestination(pendingTarget, account, saved.index.hosts);
    if (destination !== 'here') {
      setPendingTarget(null);
      if (destination === 'unknown') {
        Alert.alert('Choose the original host', 'This older notification does not identify its host. Open the item from the original host’s history.');
      } else if (destination === 'unpaired' || destination.id === activeId || !saved.credentials[destination.id]) {
        Alert.alert('Update unavailable', 'This phone is no longer paired with the account that received this update.');
      } else {
        Alert.alert(`Open update on ${destination.name}?`, 'Switching hosts discards unsent drafts on the current host.', [
          { text: 'Cancel', style: 'cancel' },
          { text: 'Switch host', onPress: async () => {
            const index = selectHost(saved.index, destination.id);
            try {
              await saveIndex(index);
              setSaved(current => ({ ...current, index }));
              setView('chat');
              setPendingTarget(pendingTarget);
            } catch {
              Alert.alert('Could not switch hosts', 'Check secure storage and try again.');
            }
          } },
        ]);
      }
      return;
    }
    const request = () => {
      if (pendingTarget.targetId) setRequested({
        id: pendingTarget.targetId, screen: pendingTarget.screen, account, nonce: ++requestNonce.current,
      });
    };
    if (pendingTarget.screen === 'zots') {
      if (onDevice || !credential) { setPendingTarget(null); return; }
      if (!automationsChecked) return;
      if (automations?.settings.persistent_agent_enabled) {
        setBanner(null);
        setAgent((current) => current === 'shown' ? 'hidden' : current);
        setZotsOpened(true);
        setView('zots');
        request();
      }
      setPendingTarget(null);
      return;
    }
    if (pendingTarget.screen === 'agent') {
      if (onDevice || !credential) { setPendingTarget(null); return; }
      setBanner(null);
      setView('chat');
      setAgent('shown');
      request();
      setPendingTarget(null);
      return;
    }
    setBanner(null);
    setAgent((current) => current === 'shown' ? 'hidden' : current);
    if (pendingTarget.screen === 'generate') {
      setGenerateOpened(true);
      setView('generate');
    } else if (pendingTarget.screen === 'chat') {
      setView('chat');
      request();
    }
    setPendingTarget(null);
  }, [pendingTarget, starting, onDevice, credential, readyHost, automationsChecked, automations, account, activeId, saved]);

  useEffect(() => {
    let active = true;
    void loadHosts().then(async (loaded) => {
      await Promise.all(Object.values(loaded.credentials)
        .filter(stored => !conflictingTrust(stored, loaded.credentials))
        .map((stored) => pinCertificate(stored.origin, stored.certificateSha256)));
      if (active) setSaved(loaded);
    }).catch(() => {
      if (active) setStorageError('Could not read the saved hosts. Pair again.');
    }).finally(() => { if (active) setStarting(false); });
    return () => { active = false; };
  }, []);

  // A request to a host that was switched away from can still fail; that says nothing about this one.
  const latestCredential = useRef(credential);
  latestCredential.current = credential;
  function reportAccess(error: unknown) {
    if (credential !== latestCredential.current) return;
    // The owner can change what this phone's user may do while the app is open; ask the host again.
    if (error instanceof DaemonError && error.status === 403) { setRevision((value) => value + 1); return; }
    const pairAgain = error instanceof DaemonError && [401, 409].includes(error.status ?? 0);
    setAccess({ message: errorText(error), pairAgain, revoked: error instanceof DaemonError && error.status === 401 });
    // A host that cannot be reached for now keeps its screens: a draft, an open conversation or a running
    // task must not be lost to a change of network.
    if (pairAgain) setVerified(null);
  }

  useEffect(() => {
    setAccess(null);
    if (!credential) return;
    if (trustConflict) {
      setAccess({ message: 'Saved hosts at this address have different certificates. Check with the owner, then remove the old entry in Hosts and settings.', pairAgain: false });
      return;
    }
    let active = true;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let checking = false;
    let again = false;
    const verify = async () => {
      // A check started before the app was backgrounded can still be waiting on a dead connection.
      if (checking) { again = true; return; }
      checking = true;
      try {
        // Only confirmed, saved credentials can update the shared network client.
        await pinCertificate(credential.origin, credential.certificateSha256);
        if (!active) return;
        // The first request after returning to the foreground often fails before the network is back.
        const result = await withReconnect({
          attempt: async () => {
            // A connection that died in the background can otherwise wait indefinitely.
            const timeout = new AbortController();
            const timer = setTimeout(() => timeout.abort(), 8_000);
            try {
              return await daemonClient((url, init) => fetch(url, { ...init, signal: timeout.signal }), credential).verify();
            } catch (error) {
              if (!timeout.signal.aborted) throw error;
              throw new UnreachableError('The host did not answer. Check the network and that Brazier is running there.');
            } finally {
              clearTimeout(timer);
            }
          },
          transient: (error) => error instanceof UnreachableError,
          wanted: () => active,
        });
        if (!active) return;
        setVerified({ credential, host: result });
        // A check on return to the foreground can succeed after an earlier one failed.
        setAccess(null);
        // The owner's phone learns whether the host has other users, so one person alone is not shown a name.
        const shared = result.user?.role === 'admin' && result.scopes.includes('management')
          ? await daemonClient(fetch, credential).users().then(({ data }) => data.length > 1, () => undefined) : undefined;
        if (!active) return;
        setSaved((current) => {
          const id = hostId(credential);
          const entry = current.index.hosts.find((host) => host.id === id);
          const named = followHostName(current.index, id, result.displayName);
          const index = identifyHost(named, id, result.user && {
            id: result.user.id, name: result.user.name, role: result.user.role,
            ...((shared ?? entry?.user?.shared) ? { shared: true } : {}),
          });
          if (index === current.index) return current;
          void saveIndex(index).catch(() => undefined);
          return { ...current, index };
        });
      } catch (error) {
        const reason = error instanceof UnreachableError
          ? await checkLocalNetwork(credential.origin, 5_000).then(() => error, (cause: unknown) => cause)
          : error;
        // A check cut off by the app leaving the foreground is repeated on return.
        if (active && AppState.currentState === 'active') {
          reportAccess(reason);
          // Keep trying while the app is open: the network usually comes back without the user doing anything.
          if (error instanceof UnreachableError) {
            clearTimeout(retry);
            retry = setTimeout(() => { if (active && AppState.currentState === 'active') void verify(); }, RETRY_UNREACHABLE_MS);
          }
        }
      } finally {
        checking = false;
        if (active && again) { again = false; void verify(); }
      }
    };
    void verify();
    const listener = AppState.addEventListener('change', (state) => { if (state === 'active') void verify(); });
    return () => { active = false; clearTimeout(retry); listener.remove(); };
  }, [credential, revision, trustConflict]);

  // Android's back button and gesture follow the on-screen back buttons instead of closing the app.
  const agentShown = agent === 'shown';
  const hasHost = !!credential;
  useEffect(() => {
    const listener = BackHandler.addEventListener('hardwareBackPress', () => {
      const step = backStep({ view, agentShown, onDevice, hasHost, hostModelsFrom });
      if (!step) return false;
      if ('view' in step) setView(step.view);
      else setAgent(step.agent);
      return true;
    });
    return () => listener.remove();
  }, [view, agentShown, onDevice, hasHost, hostModelsFrom]);

  async function update(change: () => Promise<SavedHosts>, failure: string) {
    setStorageError('');
    try {
      setSaved(await change());
    } catch {
      setStorageError(failure);
    }
  }

  const remove = (id: string) => update(async () => {
    const index = await deleteHost(saved.index, id);
    const { [id]: _removed, ...credentials } = saved.credentials;
    return { index, credentials };
  }, 'Could not remove the saved host. Check secure storage and try again.');

  const applyIndex = (index: SavedHosts['index']) => update(async () => {
    await saveIndex(index);
    return { ...saved, index };
  }, 'Could not save the host list.');

  if (starting) return <View style={styles.empty}><Busy label="Starting…" /></View>;

  // Pairing another host is cancellable. Keep drafts and in-flight work mounted until the host changes.
  const first = !credential && !onDevice;
  const pairing = view === 'pairing' || first
    ? <KeyboardScreen onEdgeSwipe={first ? undefined : () => setView('settings')}>
      <Pairing saved={saved.credentials} header={first || storageError ? <>
        {first ? <View style={{ alignItems: 'center', gap: 4, paddingTop: 36, paddingBottom: 22 }}>
          <Image accessible={false} source={require('../../../assets/brazier-icon.png')} style={{ width: 84, height: 84, borderRadius: 21, marginBottom: 12 }} />
          <Text accessibilityRole="header" style={[styles.brand, { fontSize: 32 }]}>Brazier</Text>
          <Text style={[styles.subtitle, { fontSize: 16 }]}>Your own AI, on the go</Text>
        </View> : null}
        {storageError ? <ErrorText message={storageError} /> : null}
      </> : null} footer={!credential && !onDevice ? <Action label="Use models on this device instead" quiet
        onPress={() => { void applyIndex(selectHost(saved.index, DEVICE_ID)); setView('chat'); }} /> : null}
        onCancel={credential || onDevice ? () => setView('settings') : undefined} onPaired={async (issued, name, user) => {
        const index = await saveHost(saved.index, issued, name, user && { id: user.id, name: user.name, role: user.role });
        setSaved({ index, credentials: { ...saved.credentials, [hostId(issued)]: issued } });
        setStorageError('');
        setView('chat');
      }} />
    </KeyboardScreen> : null;
  if (first) return pairing;

  const host = readyHost;
  const name = credential ? hostLabel(saved.index, hostId(credential), credential.origin) : 'This device';

  const voiceHost = host && hostBackend && credential && host.scopes.includes('inference')
    ? { client: hostBackend, asr: preferences.asr, origin: credential.origin, features: audio?.client === hostBackend ? audio.features : {}, manage: host.scopes.includes('management'), name }
    : undefined;
  const settings = <Settings onAsr={asr => onPreferences({ asr })} hiddenModes={preferences.hiddenModes} onHiddenModes={hiddenModes => onPreferences({ hiddenModes })}
      titles={preferences.titles} onTitles={titles => onPreferences({ titles })} key={activeId} saved={saved} voiceHost={voiceHost}
      client={host?.scopes.includes('management') && hostBackend ? hostBackend : undefined}
      onDefaults={() => setModelsRevision(n => n + 1)} accent={preferences.accent} onAccent={accent => onPreferences({ accent })} theme={preferences.theme} error={storageError}
      onTheme={(theme) => onPreferences({ theme })}
      toolRounds={preferences.toolRounds} onToolRounds={(toolRounds) => onPreferences({ toolRounds })}
      completionNotifications={preferences.completionNotificationsEnabled !== false}
      onCompletionNotifications={(completionNotificationsEnabled) => {
        onPreferences({ completionNotificationsEnabled });
        setCompletionNotificationsEnabled(completionNotificationsEnabled,
          () => onPreferences({ completionNotificationsEnabled: false }));
        if (!completionNotificationsEnabled) {
          cancelAllCompletionNotices();
          return;
        }
        void allowCompletionNotice().then(granted => {
          if (granted === false) Alert.alert('Completion alerts are off',
            'Allow notifications for Brazier in your device settings, then turn on Completion alerts here.', [
              { text: 'Cancel', style: 'cancel' },
              { text: 'Open settings', onPress: () => void Linking.openSettings().catch(() => undefined) },
            ]);
        });
      }}
      onSelect={(id) => { void applyIndex(selectHost(saved.index, id)); setView('chat'); }}
      onRename={(id, next) => void applyIndex(next.trim() ? renameHost(saved.index, id, next) : unnameHost(saved.index, id))}
      onRemove={(id) => void remove(id)} onAdd={() => setView('pairing')} onModels={() => setView('models')} onHostModels={() => openHostModels('settings')}
      onUsers={host?.user?.role === 'admin' && host.scopes.includes('management') ? () => setView('users') : undefined}
      onKnowledge={() => setView('knowledge')} onMemory={() => setView('memory')} onLicenses={() => setView('licenses')} onClose={() => setView('chat')} />;
  const models = <Models onClose={() => setView(onDevice ? 'chat' : 'settings')}
    onChanged={() => setModelsRevision((value) => value + 1)} />;
  const knowledge = <Knowledge client={onDevice ? null : hostBackend} scopes={host?.scopes ?? null} hostName={name}
    blocked={access?.message ?? null} onClose={() => setView(onDevice ? 'chat' : 'settings')} />;
  const hostModels = <HostModels key={account} client={onDevice || !host ? null : hostBackend} scopes={host?.scopes ?? null}
    hostName={name} blocked={host ? null : access?.message ?? null} onChanged={() => setModelsRevision((value) => value + 1)}
    onUnauthorized={reportAccess} onClose={() => setView(hostModelsFrom)} />;
  const choose = (id: string) => { void applyIndex(selectHost(saved.index, id)); setView('chat'); };
  const location = (busy = false, wide = false) => <HostSwitch saved={saved} busy={busy} wide={wide}
    status={onDevice ? 'On this phone' : access ? 'Reconnecting…' : 'Connected'} online={onDevice || !access}
    onSelect={choose} onManage={() => setView('settings')} />;
  const open = {
    chat: () => { setAgent((current) => current === 'shown' ? 'hidden' : current); setView('chat'); },
    agent: () => { setAgent('shown'); setView('chat'); },
    generate: () => { setGenerateOpened(true); setView('generate'); },
    zots: () => { setZotsOpened(true); setView('zots'); },
  };
  const offered = (mode: string) => !preferences.hiddenModes?.includes(mode);
  const modes: Mode[] = [
    { id: 'chat', label: 'Chat', icon: MessageCircle, onPress: open.chat },
    ...(offered('Agent') ? [{ id: 'agent', label: 'Agent', icon: Bot, onPress: open.agent }] : []),
    ...(offered('Generate') ? [{ id: 'generate', label: 'Generate', icon: Sparkles, onPress: open.generate }] : []),
    ...(zotsEnabled && offered('Zots') ? [{ id: 'zots', label: 'Zots', icon: Orbit, onPress: open.zots,
      count: Object.values(automations?.unread_counts ?? {}).reduce((sum, n) => sum + Math.max(n, 0), 0) }] : []),
    ...(onDevice ? [{ id: 'models', label: 'Models', icon: Library, onPress: () => setView('models') }] : []),
  ];
  const navigation: Navigation = { account, modes, host: (busy, pill) => location(busy, !pill), onSettings: () => setView('settings') };
  const licenses = <Licenses onClose={() => setView('settings')} />;
  if (credential) keepMediaFor(credential, userKey(identity));
  const users = <Users client={onDevice || access || !host?.scopes.includes('management') || host.user?.role !== 'admin' ? null : hostBackend}
    invite={credential && host ? { origin: credential.origin, hostName: name, scopes: host.scopes,
      ...(credential.certificateSha256 ? { certificateSha256: credential.certificateSha256 } : {}) } : null}
    hostName={name} onChanged={() => setRevision((value) => value + 1)} onClose={() => setView('settings')} />;
  const memory = <Memories client={onDevice || access || !host ? null : hostBackend} onDevice={onDevice} hostName={name} onClose={() => setView('settings')} />;

  const completionBanner = banner && banner.target.account === account ? <View style={{
    flexDirection: 'row', alignItems: 'center', gap: 10, marginHorizontal: 12, marginTop: 6, marginBottom: 2,
    paddingHorizontal: 15, paddingVertical: 11, borderRadius: 18, backgroundColor: palette.accentSoft,
  }}>
    <Pressable accessibilityRole="button" accessibilityLabel={`${banner.title}. Tap to view`} style={styles.flex}
      onPress={() => { const target = banner.target; setBanner(null); setPendingTarget(target); }}>
      <Text numberOfLines={1} style={[styles.listText, { flex: 0, fontWeight: '600', color: palette.accent }]}>{banner.title}</Text>
      <Text numberOfLines={1} style={styles.listMeta}>{banner.body} · Tap to view</Text>
    </Pressable>
    <Pressable accessibilityRole="button" accessibilityLabel="Dismiss notification" hitSlop={10}
      onPress={() => setBanner(null)}>
      <Glyph icon={X} size={18} />
    </Pressable>
  </View> : null;

  // Chat stays mounted behind Settings and Models so a draft or a running reply survives the visit.
  const overlay = pairing ? pairing : view === 'settings' ? settings : view === 'models' ? models : view === 'hostModels' ? hostModels : view === 'knowledge' ? knowledge : view === 'licenses' ? licenses : view === 'memory' ? memory : view === 'users' ? users : null;
  if (onDevice || !credential || !hostBackend || !generator) {
    const showGenerate = view === 'generate' && generateOpened;
    const showMain = !overlay && !showGenerate;
    return <>
      {completionBanner}
      {overlay}
      {generateOpened ? <View style={showGenerate ? styles.flex : { display: 'none' }}>
        <Generate key={DEVICE_ID} generator={deviceGenerator} hostName="This device" visible={showGenerate}
          onBackgroundComplete={(notice) => setBanner({ ...notice, target: { account, screen: 'generate', targetId: 'active' } })}
          navigation={navigation} onUnauthorized={() => undefined} onOpenModels={() => setView('models')} />
      </View> : null}
      {agent === 'unopened' ? null : <View style={showMain && agentShown ? styles.flex : { display: 'none' }}>
        <Chat hiddenModes={preferences.hiddenModes} key="device-agent" backend={agentBackend} workspace={agentBackend.workspace} credential={null}
          hostName="This device · Agent" modelsRevision={modelsRevision} disabledTools={disabledAgentTools}
          onDisabledTools={setDisabledAgentTools} onUnauthorized={() => undefined}
          navigation={navigation} onOpenModels={() => setView('models')} />
      </View>}
      <View style={showMain && !agentShown ? styles.flex : { display: 'none' }}>
        <Chat hiddenModes={preferences.hiddenModes} key={DEVICE_ID} backend={deviceBackend} credential={null} hostName="This device" modelsRevision={modelsRevision}
          disabledTools={preferences.disabledLocalTools}
          onDisabledTools={(disabledLocalTools) => onPreferences({ disabledLocalTools })} onUnauthorized={() => undefined}
          requestedConversation={requestedFor('chat')}
          navigation={navigation} onOpenModels={() => setView('models')} />
      </View>
    </>;
  }

  // A host that was reached before and cannot be for now stays on screen, with a line saying so.
  const offline = access && !access.pairAgain && host ? access : null;
  const blocked = offline ? null : access;
  if (overlay && (blocked || !host)) return overlay;

  if (blocked) {
    const access = blocked;
    return <ScrollView contentContainerStyle={[styles.panel, styles.accessPanel]}>
      <Text accessibilityRole="header" style={styles.brand}>
        {access.pairAgain ? `Pair with ${name} again` : `Can’t reach ${name}`}</Text>
      <Text accessibilityRole="alert" style={styles.body}>{access.revoked && identity?.role === 'member'
        ? `This phone no longer has access to ${name} as ${identity.name}. The host’s owner removed this device or ${identity.name}’s account. Ask them for a new invitation, then pair again.`
        : access.message}</Text>
      {storageError ? <ErrorText message={storageError} /> : null}
      {location()}
      {access.pairAgain
        ? <Action label="Pair again" onPress={() => setView('pairing')} />
        : <Action label="Retry connection" onPress={() => setRevision((value) => value + 1)} />}
      <Action label="Hosts and settings" quiet onPress={() => setView('settings')} />
      <Action label="Remove this host" danger onPress={() => Alert.alert(
        `Remove ${name}?`, 'This device forgets the host. Revoke the device on the host to end its access.',
        [{ text: 'Cancel', style: 'cancel' },
          { text: 'Remove', style: 'destructive', onPress: () => void remove(hostId(credential)) }],
      )} />
    </ScrollView>;
  }

  if (!host) {
    return <View style={styles.empty}><Busy label={`Connecting to ${name}…`} />
      {location()}
      <Action label="Hosts and settings" quiet onPress={() => setView('settings')} /></View>;
  }

  // Chat stays mounted behind Settings, Generate, Zots and Agent so a draft or a running reply survives the visit.
  const showGenerate = view === 'generate' && generateOpened;
  const showZots = view === 'zots' && zotsOpened && zotsEnabled;
  const main = overlay || showGenerate || showZots ? null : agent === 'shown' ? 'agent' : 'chat';
  return <>
    {completionBanner}
    {offline ? <Pressable accessibilityRole="button" accessibilityLabel={`Can’t reach ${name}. Retry now`}
      style={[styles.strip, { backgroundColor: palette.dangerSoft }]} onPress={() => setRevision((value) => value + 1)}>
      <Glyph icon={WifiOff} size={15} color={palette.danger} />
      <Text accessibilityLiveRegion="polite" numberOfLines={2} style={[styles.listMeta, styles.flex, { color: palette.danger }]}>Can’t reach {name}. Reconnecting…</Text>
      <Text style={[styles.label, { color: palette.danger }]}>Retry</Text>
    </Pressable> : null}
    {downloads && main === 'chat' ? <Pressable style={styles.strip} accessibilityRole="button" onPress={() => openHostModels('chat')}>
      <Glyph icon={Download} size={15} /><Text numberOfLines={1} style={[styles.listMeta, styles.flex]}>{downloads}</Text>
      <Glyph icon={ChevronRight} size={15} color={palette.muted} />
    </Pressable> : null}
    {overlay}
    {/* Stays mounted once opened so a running generation is not lost on returning to the chat. */}
    {generateOpened ? <View style={showGenerate ? styles.flex : { display: 'none' }}>
      <Generate key={account} generator={generator} hostName={name} visible={showGenerate}
        onBackgroundComplete={(notice) => setBanner({ ...notice, target: { account, screen: 'generate', targetId: 'active' } })}
        navigation={navigation} onUnauthorized={reportAccess} />
    </View> : null}
    {/* Stays mounted once opened so a running Zot reply survives switching back to Chat. */}
    {zotsOpened && zotsEnabled ? <View style={showZots ? styles.flex : { display: 'none' }}>
      <Zots key={account} client={hostBackend} hostName={name} visible={showZots}
        initialOverview={automations} requestedAgent={requestedFor('zots')}
        onOverview={setAutomations}
        onBackgroundComplete={({ title, body, agentId }) => setBanner({ title, body, target: { account, screen: 'zots', targetId: agentId } })}
        navigation={navigation} onUnauthorized={reportAccess} />
    </View> : null}
    <View style={main === 'chat' ? styles.flex : { display: 'none' }}>
      <Chat hiddenModes={preferences.hiddenModes} titles={preferences.titles} voiceHost={main === 'chat' ? voiceHost : undefined} key={account} backend={hostBackend} onModel={setChatModel} credential={credential} hostName={name} modelsRevision={modelsRevision}
        disabledTools={preferences.disabledTools} onDisabledTools={(disabledTools) => onPreferences({ disabledTools })}
        onOpenHostModels={host.scopes.includes('management') ? () => openHostModels('chat') : undefined}
        onUnauthorized={reportAccess} navigation={navigation} requestedConversation={requestedFor('chat')} />
    </View>
    {agent === 'unopened' ? null : <View style={main === 'agent' ? styles.flex : { display: 'none' }}>
      {host.scopes.includes('agent')
        ? <Agent chatModel={chatModel} voiceHost={main === 'agent' ? voiceHost : undefined} key={account} credential={credential} hostName={name} onUnauthorized={reportAccess}
          visible={main === 'agent'} modelsRevision={modelsRevision}
          onOpenHostModels={host.scopes.includes('management') ? () => openHostModels('chat') : undefined}
          requestedSession={requestedFor('agent')}
          onBackgroundComplete={({ title, body, sessionId }) => setBanner({ title, body, target: { account, screen: 'agent', targetId: sessionId } })}
          navigation={navigation} />
        : <AgentUnavailable hostName={name} userName={host.user?.role === 'member' && !host.user.agent_allowed ? host.user.name : undefined}
          onRetry={() => setRevision((value) => value + 1)} onBack={() => setAgent('hidden')} />}
    </View>}
  </>;
}
