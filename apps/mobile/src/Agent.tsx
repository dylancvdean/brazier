import { subagentName } from './agent/state.ts';
import { turnReasoning } from './turnReasoning.ts';
import { ArrowDown, ArrowUp, Ban, Box, Check, ChevronDown, ChevronLeft, Clock, Folder, LockKeyhole, MessagesSquare, PanelLeft, ScanSearch, Settings2, ShieldCheck, ShieldQuestion, Square, SquarePen, Trash2, TriangleAlert, Wrench, X } from 'lucide-react-native';
import { VoiceButton, type VoiceHost } from './Voice.tsx';
import { fetch } from 'expo/fetch';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { createBottomFollower } from './bottomFollower.ts';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator, Alert, AppState, Keyboard, Modal, Pressable, SafeAreaView, ScrollView, Text, View,
} from 'react-native';
import { AgentController } from './agent/controller.ts';
import { agentApi } from './agent/rest.ts';
import {
  agentErrorText, applyEvent, argsPreview, followupState, emptyView, locationLine, PERMISSION_LABELS, permissionModesFor,
  CONTINUE_PROMPT, runIsActive, runWasInterrupted, selectableTools, summaryLine, unsentPrompt, transcriptRows, viewFromDetail,
  type AgentApproval, type AgentCapabilities, type AgentPermissionMode, type AgentSessionSummary, type AgentTool,
  type Delegation, type AgentSessionDetail, type AgentView, type TimelineEntry,
} from './agent/state.ts';
import { daemonClient, DaemonError, UnreachableError, type Credential, type Model } from './api.ts';
import { withReconnect } from './reconnect.ts';
import { Markdown } from './Markdown.tsx';
import { useTheme } from './theme.ts';
import { DrawerHeader, DrawerLink, SelectionMark, Glyph, Action, barTextScale, Busy, dragDismiss, ErrorText, errorText, IconButton, Reasoning, ToolBar, KeyboardScreen, Queued, Sheet, TextInput, useStyles } from './ui.tsx';
import { runStatusLabel } from './errors.ts';

type Draft = { runtime?: 'light' | 'heavy' | 'simple' | 'powerful'; model: string; workspace: string; mode: AgentPermissionMode; tools: string[] | null };

const folderName = (path: string) => path.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || path;

/** Shown in place of Agent when the paired key cannot use it. */
export function AgentUnavailable({ hostName, userName, onRetry, onBack }: {
  /** Set when the host's owner has Agent turned off for this phone's user, whatever the device was paired with. */
  hostName: string; userName?: string; onRetry?: () => void; onBack: () => void;
}) {
  const styles = useStyles();
  if (userName) return <View style={styles.panel}>
    <Text style={styles.brand}>Agent</Text>
    <Text accessibilityRole="header" style={styles.heading}>Agent is off for {userName} on {hostName}</Text>
    <Text style={styles.body}>
      Agent tasks read and change files and run commands on the host, so its owner decides who may run them.
      Chat and generation still work.</Text>
    <Text style={styles.body}>
      Ask the owner of {hostName} to allow Agent for {userName} in Manage → Connections on the host.
      If this device was paired without Agent, it also needs a new invite with “Agent” turned on.</Text>
    {onRetry ? <Action label="Check again" quiet onPress={onRetry} /> : null}
    <Action label="Back to chat" onPress={onBack} />
  </View>;
  return <View style={styles.panel}>
    <Text style={styles.brand}>Agent</Text>
    <Text style={styles.heading}>This device cannot run agent tasks on {hostName}</Text>
    <Text style={styles.body}>
      Agent tasks read and change files and run commands on the host, so the host has to allow them for each device.
      This device was paired without that permission.</Text>
    <Text style={styles.body}>
      On the host, open Manage → Connections, create a new invite with “Agent” turned on, and pair this device again.</Text>
    <Action label="Back to chat" onPress={onBack} />
  </View>;
}

function ToolRow({ entry }: { entry: TimelineEntry }) {
  const styles = useStyles();
  const palette = useTheme();
  const [open, setOpen] = useState(false);
  const bad = entry.status === 'failed' || entry.status === 'denied';
  const StatusIcon = { running: Clock, reviewing: ScanSearch, 'awaiting-approval': ShieldQuestion, completed: Check, failed: X, denied: Ban }[entry.status];
  const state = {
    running: 'running', reviewing: 'checking', 'awaiting-approval': 'needs approval', completed: '', failed: 'failed',
    denied: 'denied',
  }[entry.status];
  return <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} accessibilityLabel={`${entry.tool} ${state}`} style={styles.card}
    onPress={() => setOpen(!open)}>
    <View style={[styles.row, { flexWrap: 'nowrap' }]}>
      <Glyph icon={StatusIcon} color={bad ? palette.danger : palette.accent} />
      <Text numberOfLines={open ? 6 : 1} style={[styles.mono, styles.flex]}>
        <Text style={{ color: palette.text, fontWeight: '700' }}>{entry.tool}</Text>
        {'  '}{argsPreview(entry.tool, entry.args)}</Text>
      <Text style={[styles.listMeta, bad && { color: palette.danger }]}>
        {entry.environment === 'host' ? 'host' : 'sandbox'}{state ? ` · ${state}` : ''}</Text>
    </View>
    {entry.reviewNote ? <Text style={styles.listMeta}>{entry.reviewNote}</Text> : null}
    {open ? <>
      <Text selectable style={styles.mono}>{JSON.stringify(entry.args, null, 2)}</Text>
      {entry.error ? <Text selectable style={[styles.mono, { color: palette.danger }]}>{entry.error}</Text> : null}
      {entry.output ? <Text selectable style={styles.mono}>{entry.output}</Text> : null}
      {entry.truncated ? <Text style={styles.listMeta}>The host supplied a shortened result.</Text> : null}
      {entry.changedPaths?.length ? <Text style={styles.listMeta}>Changed: {entry.changedPaths.join(', ')}</Text> : null}
      {entry.sandbox && !entry.sandbox.isolated ? <Text style={styles.listMeta}>{entry.sandbox.detail}</Text> : null}
    </> : null}
  </Pressable>;
}

function ApprovalCard({ approval, busy, reviewNote, onDecide }: {
  approval: AgentApproval; busy: boolean; reviewNote?: string;
  onDecide: (approval: AgentApproval, decision: 'approve' | 'deny', scope?: 'once' | 'session') => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const elevation = approval.elevation;
  const host = approval.environment === 'host' || !!elevation.requested_host_execution;
  const paths = elevation.requested_filesystem_paths ?? [];
  const facts: [string, string, boolean][] = [
    ['Tool', `${approval.tool} · ${approval.risk}`, false],
    ['Environment', host ? 'Host — no sandbox, full user privileges' : `Sandbox · ${approval.sandbox.backend}`, host],
    ['Runs on', locationLine(approval.execution_location), false],
    ...(elevation.proposed_command ? [['Command', elevation.proposed_command, false] as [string, string, boolean]] : []),
    ['Filesystem', paths.length ? paths.map((entry) => `${entry.path}${entry.write ? ' (write)' : ' (read)'}`).join(', ')
      : 'Inside the workspace only', paths.length > 0],
    ['Network', elevation.requested_network_access ? 'Outbound access requested' : 'Blocked', !!elevation.requested_network_access],
  ];
  return <View accessibilityRole="alert" style={[styles.card, { borderColor: host ? palette.danger : palette.accent }]}>
    <View style={styles.inline}>
      <Glyph icon={host ? TriangleAlert : LockKeyhole} color={host ? palette.danger : palette.accent} />
      <Text style={[styles.body, styles.flex, { fontWeight: '700' }]}>{approval.summary}</Text>
    </View>
    {elevation.reason ? <Text style={styles.listMeta}>{elevation.reason}</Text> : null}
    {facts.map(([label, value, warn]) => <View key={label} style={{ flexDirection: 'row', gap: 8 }}>
      <Text style={[styles.listMeta, { width: 86 }]}>{label}</Text>
      <Text selectable style={[styles.mono, styles.flex, warn && { color: palette.danger }]}>{value}</Text>
    </View>)}
    {!approval.sandbox.isolated ? <Text style={[styles.listMeta, { color: palette.danger }]}>{approval.sandbox.detail}</Text> : null}
    {reviewNote ? <View style={styles.inline}>
      <ActivityIndicator size="small" color={palette.accent} />
      <Text style={[styles.listMeta, styles.flex]}>{reviewNote}</Text>
    </View> : null}
    <View style={styles.row}>
      <Action label="Deny" danger disabled={busy} onPress={() => onDecide(approval, 'deny')} />
      {approval.allow_session_scope
        ? <Action label="Allow for session" quiet disabled={busy} onPress={() => onDecide(approval, 'approve', 'session')} /> : null}
      <Action label="Allow once" disabled={busy} onPress={() => onDecide(approval, 'approve', 'once')} />
    </View>
  </View>;
}

function ChildCard({ child, live, onOpen }: {
  child: Delegation; live: boolean; onOpen: () => void;
}) {
  const styles = useStyles();
  const { childSessionId: id, status, report } = child;
  const review = child.recoveryState === 'needs-review';
  const running = live && !review && ['queued', 'running', 'awaiting-approval'].includes(status);
  const pending = running && (status === 'awaiting-approval' || child.approvalId || child.approvals?.length);
  const title = child.name || subagentName(id);
  const latest = child.toolActivity?.at(-1);
  return <Pressable accessibilityRole="button" style={styles.card} onPress={onOpen}>
    <Text style={styles.listText}>{title}</Text>
    <Text style={styles.listMeta} numberOfLines={1}>{[child.role, child.model].filter(Boolean).join(' · ')}</Text>
    <Text style={review || child.error ? styles.error : styles.listMeta}>
      {review ? 'Needs review on host' : pending ? 'Review approval' : status}
      {latest ? ' · ' + latest.tool + ' ' + latest.status : ''}
      {report?.filesChanged?.length ? ' · ' + report.filesChanged.length + ' files' : ''}</Text>
    {child.summary ? <Text numberOfLines={2} style={styles.listMeta}>{child.summary}</Text> : null}
  </Pressable>;
}

function ChildDetail({ child, api, parent, controls, live, onBack }: {
  child: Delegation; api: ReturnType<typeof agentApi>; parent: string; controls: boolean; live: boolean; onBack: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [detail, setDetail] = useState<AgentSessionDetail>();
  const [reload, refresh] = useState(0);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const { childSessionId: id, childRunId: run, status, report } = child;
  const review = child.recoveryState === 'needs-review';
  const running = live && !review && ['queued', 'running', 'awaiting-approval'].includes(status);
  const latest = child.toolActivity?.at(-1);

  // Only blank out the transcript when switching to a different subagent, never on live ticks.
  useEffect(() => {
    setDetail(undefined);
    setError('');
    setNotice('');
  }, [id]);

  useEffect(() => {
    let current = true;
    api.session(id).then(data => {
      if (current && data.session.id === id) {
        setDetail(data);
        setError('');
      }
    }, cause => { if (current) setError(errorText(cause)); });
    return () => { current = false; };
  }, [api, id, run, status, child.approvalId, child.toolCount, latest?.tool, latest?.status, reload]);

  async function act(action: () => Promise<unknown>, success: string) {
    setBusy(true);
    setNotice('');
    setError('');
    try {
      await action();
      setNotice(success);
    } catch (cause) { setError(errorText(cause)); }
    finally { setBusy(false); refresh(n => n + 1); }
  }

  function stopChild() {
    Alert.alert('Stop this subagent?', 'The parent task and other subagents can continue.', [
      { text: 'Keep running', style: 'cancel' },
      { text: 'Stop subagent', style: 'destructive', onPress: () => void act(() => controls
        ? api.manageChild(parent, child.parentRunId, id, { action: 'stop', childRunId: run })
        : api.stop(id, run!), 'Stop requested.') },
    ]);
  }

  const hasUserPrompt = !!detail?.messages.some(m => m.payload.role === 'user');
  const detailRows = useMemo(() => detail ? transcriptRows(viewFromDetail(detail)) : [], [detail]);
  return <ScrollView keyboardShouldPersistTaps="handled" nestedScrollEnabled contentContainerStyle={{ padding: 18, gap: 12 }}>
    <Pressable accessibilityRole="button" onPress={onBack} style={[styles.row, { alignSelf: 'flex-start' }]}>
      <ChevronLeft size={16} color={palette.accent} />
      <Text style={[styles.listText, { color: palette.accent }]}>All subagents</Text>
    </Pressable>
    {!hasUserPrompt && (child.task || child.prompt) ? <Text selectable style={styles.body}>{child.task || child.prompt}</Text> : null}
    <Text style={styles.listMeta}>{status} · {child.toolCount ?? detail?.tool_executions.length ?? 0} tools</Text>
    {review ? <Text style={styles.error}>Review the saved changes on the host before continuing.</Text> : null}
    {child.worktreePath ? <Text selectable style={styles.mono}>{child.worktreePath}</Text> : null}
    {error ? <Text style={styles.error}>{error}</Text> : null}
    {notice ? <Text style={styles.listMeta}>{notice}</Text> : null}
    {running && detail?.pending_approvals.filter(a => a.session_id === id && a.status === 'pending'
      && (!child.approvalId || a.id === child.approvalId)).map(a =>
      <ApprovalCard key={a.id} approval={a} busy={busy} onDecide={(approval, decision, scope) =>
        void act(() => api.decide(approval, decision, scope), 'Decision sent.')} />)}
    {running && controls ? <>
      <TextInput accessibilityLabel="Subagent guidance" placeholder="Queue guidance for this subagent"
        value={message} editable={!busy} onChangeText={setMessage} multiline style={styles.composeInput} />
      <Action label="Queue guidance" disabled={busy || !message.trim()} onPress={() => void act(async () => {
        await api.manageChild(parent, child.parentRunId, id, { action: 'message', ...(run ? { childRunId: run } : {}), message: message.trim() });
        setMessage('');
      }, 'Queued for the next turn. Pending approvals still need a decision.')} />
    </> : null}
    <View style={styles.row}>
      <Action label="Refresh" quiet disabled={busy} onPress={() => { setError(''); refresh(n => n + 1); }} />
      {running && (controls || run) ? <Action label="Stop subagent" quiet disabled={busy} onPress={stopChild} /> : null}
    </View>
    {child.summary || child.error ? <Text selectable style={styles.body}>{child.summary || child.error}</Text> : null}
    {report?.filesChanged?.map(path => <Text selectable key={path} style={styles.mono}>{path}</Text>)}
    {report?.verification?.map((v, i) => <Text selectable key={i} style={styles.mono}>{v.status} · {v.command}</Text>)}
    {report?.failures?.map((failure, i) => <Text key={i} style={styles.error}>{failure}</Text>)}
    {report?.truncated ? <Text style={styles.listMeta}>The host shortened this report.</Text> : null}
    {detailRows.map(row => {
      if (row.kind === 'tool') return <ToolRow key={row.key} entry={row.entry} />;
      const msg = row.message;
      if (msg.role === 'user') {
        return <View key={row.key} style={styles.userBubble}><Text selectable style={styles.body}>{msg.text}</Text></View>;
      }
      if (msg.role === 'system') return <Text key={row.key} style={styles.listMeta}>{msg.text}</Text>;
      if (msg.role !== 'assistant') return null;
      const reasoning = msg.reasoning?.trim();
      const text = msg.text?.trim();
      if (!reasoning && !text && !msg.error) return null;
      return <View key={row.key} style={styles.assistant}>
        {reasoning ? <Reasoning text={reasoning} /> : null}
        {text ? <Markdown text={text} /> : null}
        {msg.error ? <Text selectable style={styles.error}>{msg.error}</Text> : null}
      </View>;
    })}
  </ScrollView>;
}

const refused = (cause: unknown) => cause instanceof DaemonError && (cause.status === 401 || cause.status === 403);

export function Agent({ chatModel, voiceHost, credential, hostName, visible = true, requestedSession, onBackgroundComplete, onUnauthorized, onOpenChat, onOpenSettings }: {
  chatModel: string; voiceHost?: VoiceHost;
  credential: Credential; hostName: string;
  visible?: boolean;
  requestedSession?: { id: string; nonce: number } | null;
  onBackgroundComplete?: (notice: { title: string; body: string; sessionId: string }) => void;
  onUnauthorized: (error: unknown) => void;
  onOpenChat: () => void; onOpenSettings: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const api = useMemo(() => agentApi(fetch, credential), [credential]);
  const [view, setView] = useState<AgentView>(emptyView);
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
  const [active, setActive] = useState<AgentSessionSummary | null>(null);
  const [runningElsewhere, setRunningElsewhere] = useState(false);
  const [draft, setDraft] = useState<Draft>({ model: '', workspace: '', mode: 'ask', tools: null });
  const [models, setModels] = useState<Model[]>([]);
  const [catalog, setCatalog] = useState<AgentTool[]>([]);
  const [capabilities, setCapabilities] = useState<AgentCapabilities | null>(null);
  const [sheet, setSheet] = useState<'models' | 'workspace' | 'mode' | 'tools' | null>(null);
  const [showTeam, setShowTeam] = useState(false);
  const [selectedChildId, setSelectedChildId] = useState<string | null>(null);
  const [showDrawer, setShowDrawer] = useState(false);
  const [text, setText] = useState('');
  const [folder, setFolder] = useState('');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [deciding, setDeciding] = useState(false);
  const [atBottom, setAtBottom] = useState(true);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const activeTitleRef = useRef('');
  activeTitleRef.current = active?.title ?? '';
  const onBackgroundCompleteRef = useRef(onBackgroundComplete);
  onBackgroundCompleteRef.current = onBackgroundComplete;
  const watchedJob = useRef<string | null>(null);
  const leaveRef = useRef<(() => void) | null>(null);
  const activeId = useRef<string | null>(null);
  const mounted = useRef(true);
  useEffect(() => () => {
    mounted.current = false;
    if (watchedJob.current) cancelCompletionNotice(watchedJob.current);
  }, []);
  const scroll = useRef<ScrollView>(null);
  const follower = useRef(createBottomFollower()).current;
  const followBottom = () => {
    follower.follow();
    setAtBottom(true);
  };
  const controller = useMemo(() => new AgentController(fetch, credential, (sessionId, event) => {
    if (sessionId === activeId.current) setView((current) => applyEvent(current, event));
  }), [credential]);
  useEffect(() => () => controller.dispose(), [controller]);
  // A host run outlives this screen. Only its event subscription belongs to the phone.
  const [watch, setWatch] = useState<{ session: string; run: string; after: number; stopping?: boolean } | null>(null);
  const watchRef = useRef(watch);
  watchRef.current = watch;
  const suspended = useRef(false);
  const inactiveAt = useRef<number | null>(null);
  const resyncGeneration = useRef(0);
  const resyncController = useRef<AbortController | null>(null);
  const cancelResync = () => {
    resyncGeneration.current += 1;
    resyncController.current?.abort();
  };
  const followRun = (session: string, run: string) => {
    allowCompletionNotice();
    setRunningElsewhere(false);
    cutShort.current.delete(session);
    setView(current => ({ ...current, running: true, error: '', summary: null }));
    setSessions(current => current.map(item => item.id === session ? { ...item, last_run_status: 'running' } : item));
    setWatch({ session, run, after: 0 });
  };
  useEffect(() => {
    if (!watch) {
      if (watchedJob.current) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
      return;
    }
    const { session, run } = watch;
    let stream: AbortController | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let isLive = true;
    const disconnect = () => {
      stream?.abort();
      clearTimeout(retry);
    };
    const connect = async () => {
      disconnect();
      if (!isLive || !mounted.current || session !== activeId.current) return;
      stream = new AbortController();
      const { signal } = stream;
      try {
        await api.events(session, run, watch.after, signal, event => {
          if (signal.aborted || session !== activeId.current || event.sequence <= watch.after) return;
          watch.after = event.sequence;
          setView(current => ({ ...applyEvent(current, event), running: true }));
        }, () => {
          if (signal.aborted || session !== activeId.current) return;
          setView(current => current.progress === 'Reconnecting to task…' ? { ...current, progress: '' } : current);
        });
        if (signal.aborted || !isLive || !mounted.current) return;
        const allRuns = await api.runs(session, signal);
        const record = allRuns.find(item => item.id === run);
        if (signal.aborted || !isLive || !mounted.current || session !== activeId.current) return;
        if (!record || runIsActive(record.status)) throw Error('Task stream disconnected.');
        const detail = await api.session(session, signal);
        if (signal.aborted || !isLive || !mounted.current || session !== activeId.current) return;
        replace(detail.session);
        const nextLive = allRuns.find(item => item.id !== run && runIsActive(item.status));
        if (nextLive) {
          setView(viewFromDetail(detail));
          followRun(session, nextLive.id);
          return;
        }
        const terminal = followupState(record.status, !!watchRef.current?.stopping, queue.current.length, record.error);
        if (!terminal.proceed) unsend();
        setView(current => ({ ...viewFromDetail(detail), delegations: detail.delegations ?? current.delegations, summary: current.summary,
          error: terminal.error }));
        if (!visibleRef.current && record.status !== 'cancelled') {
          onBackgroundCompleteRef.current?.({
            title: record.status === 'failed' ? 'Agent task failed' : 'Agent task finished',
            body: detail.session.title || 'Your agent task is ready.',
            sessionId: session,
          });
        }
        setWatch(null);
      } catch (cause) {
        if (signal.aborted || !isLive || !mounted.current || session !== activeId.current) return;
        if (cause instanceof DaemonError && cause.status && cause.status >= 400 && cause.status < 500) {
          unsend();
          report(cause);
          setView(current => ({ ...current, running: false, progress: '' }));
          setWatch(null);
          return;
        }
        setView(current => ({ ...current, progress: 'Reconnecting to task…' }));
        retry = setTimeout(connect, 2000);
      }
    };
    const listener = AppState.addEventListener('change', state => {
      if (state === 'background') {
        disconnect();
        const jobId = `agent:${session}`;
        watchedJob.current = jobId;
        noticeWhenDone(
          jobId,
          {
            url: credential.origin + api.waitPath(session, run, 3600),
            apiKey: credential.apiKey,
            ...(credential.certificateSha256 ? { pin: credential.certificateSha256 } : {}),
          },
          'Agent task finished',
          activeTitleRef.current || 'Your agent task has an update.',
          { screen: 'agent', targetId: session },
        );
      } else if (state === 'active' && watchedJob.current) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
    });
    void connect();
    return () => { isLive = false; listener.remove(); disconnect(); };
  }, [api, watch]);

  // Mobile OSes suspend sockets in the background. On return to foreground, always
  // resync the active session from the host whether or not a run was being watched.
  const resyncRef = useRef<() => void>(() => undefined);
  resyncRef.current = () => {
    const generation = resyncGeneration.current += 1;
    resyncController.current?.abort();
    const controller = new AbortController();
    resyncController.current = controller;
    const { signal } = controller;
    const wanted = () => mounted.current && !signal.aborted && resyncGeneration.current === generation;
    const retryable = (cause: unknown) => cause instanceof UnreachableError;

    void withReconnect({
      attempt: () => api.sessions(signal),
      transient: retryable,
      wanted,
    }).then(stored => {
      if (wanted()) setSessions(stored);
    }, () => undefined);

    const id = activeId.current;
    if (!id) return;
    const priorWatch = watchRef.current;
    if (priorWatch?.session === id) {
      setView(current => ({ ...current, progress: 'Reconnecting to task…' }));
    }
    void withReconnect({
      attempt: async () => {
        const [detail, allRuns] = await Promise.all([api.session(id, signal), api.runs(id, signal)]);
        return { detail, allRuns };
      },
      transient: retryable,
      wanted: () => wanted() && activeId.current === id,
    }).then(({ detail, allRuns }) => {
      if (!wanted() || activeId.current !== id) return;
      replace(detail.session);
      const live = allRuns.find(item => runIsActive(item.status));
      if (live) {
        setRunningElsewhere(false);
        cutShort.current.delete(id);
        const sameLive = priorWatch?.session === id && priorWatch.run === live.id;
        setView({ ...viewFromDetail(detail), running: true, progress: '' });
        setWatch({
          session: id,
          run: live.id,
          after: sameLive ? priorWatch.after : 0,
          stopping: sameLive ? priorWatch.stopping : undefined,
        });
        return;
      }
      setRunningElsewhere(false);
      const watchedRecord = priorWatch?.session === id
        ? allRuns.find(item => item.id === priorWatch.run)
        : undefined;
      const latestRecord = watchedRecord ?? allRuns[0];
      if (watchedRecord) {
        const terminal = followupState(watchedRecord.status, !!priorWatch?.stopping, queue.current.length, watchedRecord.error);
        if (!terminal.proceed) unsend();
        setView(current => ({
          ...viewFromDetail(detail),
          delegations: detail.delegations ?? current.delegations,
          summary: current.summary,
          error: terminal.error,
        }));
      } else {
        setView({
          ...viewFromDetail(detail),
          error: latestRecord?.status === 'failed' && latestRecord.error ? agentErrorText(latestRecord.error) : '',
        });
      }
      if (priorWatch?.session === id) setWatch(null);
    }, (cause) => {
      if (!wanted() || activeId.current !== id) return;
      if (refused(cause)) onUnauthorized(cause);
      // If we were watching a run and foreground resync failed transiently, restart watch so its retry loop continues.
      if (priorWatch?.session === id) {
        setWatch({ ...priorWatch });
      }
    });
  };
  useEffect(() => {
    const listener = AppState.addEventListener('change', state => {
      if (state === 'background') {
        suspended.current = true;
        inactiveAt.current = null;
        resyncController.current?.abort();
      } else if (state === 'inactive') {
        if (inactiveAt.current === null) inactiveAt.current = Date.now();
      } else if (state === 'active') {
        const longInactive = inactiveAt.current !== null && Date.now() - inactiveAt.current > 3_000;
        inactiveAt.current = null;
        if (suspended.current || longInactive) {
          suspended.current = false;
          if (longInactive && watchRef.current) setWatch(null);
          resyncRef.current();
        }
      }
    });
    return () => {
      listener.remove();
      resyncController.current?.abort();
    };
  }, [api]);

  /** Sessions whose local run did not finish. */
  const cutShort = useRef(new Set<string>());

  const model = active?.model ?? draft.model;
  const workspace = active?.workspace_path ?? draft.workspace;
  const mode = active?.permission_mode ?? draft.mode;
  const runtime = active?.runtime_id ?? draft.runtime ?? capabilities?.default_runtime_id;
  const offered = selectableTools(catalog, active?.enabled_tools, runtime);
  const enabled = active ? active.enabled_tools ?? null : draft.tools;
  const isOn = (name: string) => enabled ? enabled.includes(name) : true;
  const enabledCount = offered.filter((tool) => isOn(tool.name)).length;
  const locked = view.running || !!watch || !!busy;
  // Host-owned runs outlive this screen, so switching tasks or starting a new task stays unlocked.
  const navLocked = !!busy || (view.running && !watch);
  // Tasks sent while the agent is working; they run in order once it is done.
  const [queued, setQueued] = useState<string[]>([]);
  const queue = useRef<string[]>([]);
  const setQueue = (next: string[]) => { queue.current = next; setQueued(next); };
  /** Puts `first` and everything queued back in the composer, ahead of what is typed there. */
  const unsend = (first: string[] = []) => {
    const unsent = [...first, ...queue.current];
    setQueue([]);
    if (unsent.length) setText((current) => [...unsent, current].filter(Boolean).join('\n\n'));
  };

  function report(cause: unknown) {
    // A refusal can mean the owner turned Agent off for this user; the app asks the host what it may do now.
    if (refused(cause)) onUnauthorized(cause);
    // A 403 can also be about this one request, such as a folder the host does not allow, so it is still shown.
    if (!(cause instanceof DaemonError && cause.status === 401)) setError(agentErrorText(errorText(cause)));
  }

  /** Run one host request with a status line; returns whether it succeeded. */
  async function attempt(label: string, task: () => Promise<void>): Promise<boolean> {
    setBusy(label);
    setError('');
    try {
      await task();
      return true;
    } catch (cause) {
      report(cause);
      return false;
    } finally {
      setBusy('');
    }
  }

  const select = (session: AgentSessionSummary | null, elsewhere = false) => {
    activeId.current = session?.id ?? null;
    setActive(session);
    setRunningElsewhere(elsewhere);
  };
  const replace = (session: AgentSessionSummary) => {
    setActive(session);
    setSessions((current) => current.map((entry) => entry.id === session.id ? session : entry));
  };
  /** After the core changed a session on the host, show what the host now holds. */
  const reload = async (id: string) => replace((await api.session(id)).session);

  const refresh = () => attempt('Refreshing…', async () => {
    const host = daemonClient(fetch, credential);
    const [available, stored, tools, limits, loaded] = await Promise.all([
      host.models(), api.sessions(), api.tools(), api.capabilities(), host.loadedModel().catch(() => null),
    ]);
    setModels(available);
    setSessions(stored);
    setCatalog(tools);
    setCapabilities(limits);
    // A new task starts where the last one was, like the desktop's remembered folder.
    setDraft((current) => ({
      ...current, model: current.model || [chatModel, loaded, stored[0]?.model].find(
        candidate => available.some(({ id }) => id === candidate)) || '',
      workspace: current.workspace || stored[0]?.workspace_path || '',
    }));
  });

  useEffect(() => { void refresh(); }, []);

  const lastChatModel = useRef(chatModel);
  useEffect(() => {
    if (chatModel === lastChatModel.current) return;
    lastChatModel.current = chatModel;
    if (models.some(({ id }) => id === chatModel)) setDraft(current => ({ ...current, model: chatModel }));
  }, [chatModel, models]);

  useEffect(() => {
    if (!requestedSession?.id) return;
    const match = sessions.find(s => s.id === requestedSession.id);
    if (match) void openSession(match);
    else void api.session(requestedSession.id).then(detail => openSession(detail.session)).catch(() => undefined);
  }, [requestedSession?.nonce]);

  function newTask() {
    unsend();
    cancelResync();
    setWatch(null);
    setShowDrawer(false);
    setShowTeam(false);
    setSelectedChildId(null);
    select(null);
    setView(emptyView);
    setError('');
  }

  async function openSession(session: AgentSessionSummary) {
    cancelResync();
    setShowDrawer(false);
    setShowTeam(false);
    setSelectedChildId(null);
    await attempt('Loading task…', async () => {
      const { detail, runningElsewhere: elsewhere, interrupted, runs, liveRun } = await api.openSession(
        session.id, () => controller.isRunning(session.id));
      // Only detach the previous session's watch and queue once the target session actually loaded.
      unsend();
      setWatch(null);
      followBottom();
      if (interrupted) cutShort.current.add(session.id);
      setSessions((current) => current.some(entry => entry.id === session.id)
        ? current.map((entry) => entry.id === session.id ? detail.session : entry)
        : [detail.session, ...current]);
      select(detail.session, elsewhere && !liveRun);
      setView(viewFromDetail(detail));
      if (!elsewhere && detail.session.last_run_status === 'failed') {
        const latest = runs[0];
        if (latest?.status === 'failed' && latest.error) setError(agentErrorText(latest.error));
      }
      if (liveRun) {
        followRun(session.id, liveRun.id);
      } else if (elsewhere) {
        const latest = await api.session(session.id);
        select(latest.session);
        setView(viewFromDetail(latest));
      }
    });
  }

  function removeSession(session: AgentSessionSummary) {
    Alert.alert('Delete this task?', `“${session.title}” and its history are removed from ${hostName}.`, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Delete', style: 'destructive', onPress: () => void attempt('Deleting…', async () => {
        if (controller.isRunning(session.id)) await controller.close(session.id).catch(() => undefined);
        await api.deleteSession(session.id);
        setSessions((current) => current.filter((entry) => entry.id !== session.id));
        if (activeId.current === session.id) { cancelResync(); setWatch(null); select(null); setView(emptyView); }
      }) },
    ]);
  }

  async function patchActiveSession(
    label: string,
    patch: { model?: string; permission_mode?: AgentPermissionMode; enabled_tools?: string[] },
    legacy: (id: string) => Promise<unknown>,
  ) {
    if (!active) return;
    const id = active.id;
    await attempt(label, async () => {
      try {
        replace(await api.patchSession(id, patch));
      } catch (cause) {
        if (!(cause instanceof DaemonError && (cause.status === 404 || cause.status === 405))) throw cause;
        await legacy(id);
        await reload(id);
      }
    });
  }

  async function chooseModel(id: string) {
    setSheet(null);
    if (!active) return setDraft((current) => ({ ...current, model: id }));
    await patchActiveSession('Changing model…', { model: id }, (sessionId) => controller.setModel(sessionId, id));
  }

  async function chooseMode(next: AgentPermissionMode) {
    setSheet(null);
    if (!active) return setDraft((current) => ({ ...current, mode: next }));
    await patchActiveSession('Changing permissions…', { permission_mode: next }, (sessionId) => controller.setPermissionMode(sessionId, next));
  }

  // The host checks the folder when a session takes it: only the owner may probe paths, so a
  // paired device learns whether a folder is allowed by using it.
  async function chooseWorkspace(path: string) {
    const wanted = path.trim();
    if (!wanted) return;
    if (!active) {
      setDraft((current) => ({ ...current, workspace: wanted }));
      return setSheet(null);
    }
    const applied = await attempt('Checking folder…', async () => {
      replace(await api.setWorkspace(active.id, wanted));
      // Only drop a legacy controller session if it was actually running; never fail after PATCH succeeded.
      if (controller.isRunning(active.id)) await controller.close(active.id).catch(() => undefined);
    });
    if (applied) setSheet(null);
  }

  async function setTools(names: string[]) {
    if (!active) return setDraft((current) => ({ ...current, tools: names }));
    await patchActiveSession('Changing tools…', { enabled_tools: names }, (sessionId) => controller.setTools(sessionId, names));
  }
  const toggleTool = (name: string) => {
    const current = offered.filter((tool) => isOn(tool.name)).map((tool) => tool.name);
    void setTools(current.includes(name) ? current.filter((other) => other !== name) : [...current, name]);
  };

  function submit() {
    if (runningElsewhere) return;
    const prompt = text.trim();
    if (!prompt) return;
    if (!model) return setError('Choose a model before starting a task.');
    if (!workspace) return setError('Choose a folder on the host first. The agent works inside it.');
    setText('');
    if (locked) return setQueue([...queue.current, prompt]);
    Keyboard.dismiss();
    void send(prompt);
  }

  // Failures and external stops return queued work to the composer.
  useEffect(() => {
    if (locked || runningElsewhere || !queued.length) return;
    if (view.error || error) return unsend();
    setQueue(queued.slice(1));
    void send(queued[0]);
  }, [locked, runningElsewhere, queued]);

  async function send(prompt: string) {
    cancelResync();
    followBottom();
    let session = active;
    if (!session) {
      const created = await attempt('Starting task…', async () => {
        session = await api.createSession({
          title: Array.from(prompt).slice(0, 60).join(''), workspace_path: workspace, model, permission_mode: mode,
          ...(draft.runtime ? { runtime_id: draft.runtime } : {}),
          ...(draft.tools ? { enabled_tools: draft.tools } : {}),
        });
        select(session);
        setSessions((current) => [session!, ...current]);
      });
      if (!created || !session) return unsend([prompt]);
    }
    const id = session.id;
    setError('');
    setView((current) => ({
      ...current, running: true, summary: null, error: '',
      messages: [...current.messages, { role: 'user', text: prompt, timestamp: new Date().toISOString() }],
    }));
    cutShort.current.delete(id);
    let hosted = false;
    try {
      try {
        const run = await api.start(id, prompt);
        hosted = true;
        followRun(id, run.id);
        return;
      } catch (cause) {
        // Only hosts without the runs endpoint need the phone's legacy loop.
        if (!(cause instanceof DaemonError && (cause.status === 404 || cause.status === 405))) throw cause;
        await controller.run(id, prompt);
      }
    } catch (cause) {
      cutShort.current.add(id);
      if (activeId.current === id) {
        setView((current) => ({ ...current, running: false }));
        report(cause);
      }
    } finally {
      if (!hosted) void api.session(id).then(({ session: stored }) => {
        setSessions((current) => current.map((entry) => entry.id === id ? stored : entry));
        if (activeId.current === id) setActive(stored);
      }).catch(() => undefined);
    }
  }

  /** Carries on a run that did not finish. A task the host never received is sent again rather than "continued". */
  async function resume() {
    if (!active) return;
    cancelResync();
    const id = active.id;
    let prompt = CONTINUE_PROMPT;
    const read = await attempt('Loading task…', async () => {
      const detail = await api.session(id);
      const runs = await api.runs(id).catch(cause => {
        if (cause instanceof DaemonError && (cause.status === 404 || cause.status === 405)) return [];
        throw cause;
      });
      const existing = runs.find(run => runIsActive(run.status) || run.status === 'interrupted');
      if (existing?.status === 'interrupted' && existing.canResume === false) {
        prompt = '';
        setView(viewFromDetail(detail));
        Alert.alert('Review the interrupted task', 'The host cannot safely repeat the last action. Check the workspace and subagent reports before ending this run and sending new instructions.', [
          { text: 'Keep for review', style: 'cancel' },
          { text: 'End interrupted run', style: 'destructive', onPress: () => void attempt('Ending run…', async () => {
            await api.stop(id, existing.id);
            const latest = await api.session(id);
            if (activeId.current === id) {
              cutShort.current.delete(id);
              replace(latest.session);
              setView(viewFromDetail(latest));
            }
          }) },
        ]);
        return;
      }
      if (existing) {
        if (existing.status === 'interrupted') await api.resume(id, existing.id);
        prompt = '';
        setView(viewFromDetail(detail));
        followRun(id, existing.id);
        return;
      }
      const asked = unsentPrompt(view.messages, detail.messages.map((record) => record.payload));
      if (asked === null) return;
      prompt = asked;
      // The loaded session may hold the task though the host does not: load it afresh so it is not sent twice over.
      await controller.close(id).catch(() => undefined);
      if (activeId.current === id) setView(viewFromDetail(detail));
    });
    if (read && prompt && activeId.current === id) void send(prompt);
  }

  async function stop(interrupt = false, index?: number) {
    if (!active || watch?.stopping) return;
    if (interrupt) {
      const prompt = index === undefined ? text.trim() : queue.current[index];
      if (!watch || !prompt) return;
      setError('');
      setQueue([prompt, ...queue.current.filter((_, at) => at !== index)]);
      if (index === undefined) setText('');
      Keyboard.dismiss();
    } else unsend();
    try {
      if (watch) {
        // Acknowledging cancellation doesn't release the session. The stream
        // unlocks the queue only after the host confirms a terminal status.
        const currentWatch = watch;
        setWatch(current => current && current.session === currentWatch.session && current.run === currentWatch.run
          ? { ...current, stopping: true } : current);
        await api.stop(active.id, currentWatch.run);
      } else await controller.cancel(active.id);
    } catch (cause) {
      if (watch) {
        if (watch.session !== activeId.current || watchRef.current?.run !== watch.run) return;
        setWatch(current => current ? { ...current, stopping: false } : current);
        unsend();
      }
      report(cause);
    }
  }

  async function decide(approval: AgentApproval, decision: 'approve' | 'deny', scope?: 'once' | 'session') {
    setDeciding(true);
    try {
      await api.decide(approval, decision, scope);
      setView((current) => ({ ...current, approvals: current.approvals.filter((entry) => entry.id !== approval.id) }));
    } catch (cause) {
      report(cause);
    } finally {
      setDeciding(false);
    }
  }

  // A run that failed, or was cut short by the app closing, is carried on from where it stopped.
  const unfinished = !!active && !view.running && !runningElsewhere && !busy && !queued.length &&
    (!!view.error || active.last_run_status === 'failed' || runWasInterrupted(active.last_run_status) || cutShort.current.has(active.id));
  const rows = useMemo(() => transcriptRows(view), [view.messages, view.timeline]);
  const thoughts = useMemo(() => turnReasoning(rows, row => row.kind === 'message' ? {
    key: row.key, role: row.message.role,
    reasoning: row.message.role === 'assistant' ? row.message.reasoning : undefined,
  } : undefined), [rows]);
  const groups = useMemo(() => {
    const grouped = new Map<string, TimelineEntry[]>();
    let group: TimelineEntry[] | undefined;
    for (const row of rows) {
      if (row.kind === 'message') {
        if (row.message.role === 'user') group = undefined;
      } else {
        if (!group) grouped.set(row.key, group = []);
        group.push(row.entry);
      }
    }
    return grouped;
  }, [rows]);
  const modes = permissionModesFor(capabilities);
  const folders = [...new Set(sessions.flatMap((session) => session.workspace_path ? [session.workspace_path] : []))];
  const childApproval = watch && view.delegations.some(child => child.parentRunId === watch.run &&
    (child.status === 'awaiting-approval' || child.approvalId || child.approvals?.length));
  const status = busy || (childApproval && 'A subagent needs approval…') || view.progress || (runningElsewhere ? 'Running elsewhere. Reopen this task to refresh.'
    : view.running ? view.approvals.length ? 'Waiting for your approval…' : 'Working…' : '');
  const blank = !view.delegations.length && rows.length === 0 && !view.running && !queued.length;
  const modelName = (id: string) => models.find((entry) => entry.id === id)?.name ?? id;
  const chip = (label: string, hint: string, target: NonNullable<typeof sheet>) =>
    <Pressable accessibilityRole="button" accessibilityLabel={hint} disabled={locked || runningElsewhere}
      hitSlop={6} style={[styles.chip, target === 'models' && styles.modelPicker, (locked || runningElsewhere) && styles.disabled]} onPress={() => { setFolder(workspace); setSheet(target); }}>
      <Glyph icon={{ workspace: Folder, tools: Wrench, mode: ShieldCheck, models: Box }[target]} size={15} />
      <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{label}</Text><Glyph icon={ChevronDown} size={14} />
    </Pressable>;

  return <KeyboardScreen>
    <View style={styles.topBar}>
      <IconButton icon={PanelLeft} label="Tasks" onPress={() => {
        Keyboard.dismiss();
        setShowDrawer(true);
        void api.sessions().then(setSessions).catch((cause) => { if (refused(cause)) onUnauthorized(cause); });
      }} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>{active?.title ?? 'New task'}</Text>
      {chip(modelName(model) || 'Choose model', 'Choose model', 'models')}
      <IconButton icon={SquarePen} label="New task" disabled={navLocked} onPress={newTask} />
    </View>
    <View style={[styles.row, { paddingHorizontal: 10, paddingVertical: 8 }]}>
      {chip(workspace ? folderName(workspace) : 'Choose folder', 'Choose folder', 'workspace')}
      {chip(PERMISSION_LABELS[mode].title, 'Permissions', 'mode')}
      {chip(`${enabledCount}`, `Tools, ${enabledCount} of ${offered.length} on`, 'tools')}
    </View>
    {active && view.delegations.length ? <Pressable accessibilityRole="button" onPress={() => setShowTeam(true)}
      style={[styles.row, { paddingHorizontal: 14, paddingVertical: 10, justifyContent: 'space-between' }]}>
      <Text style={styles.listText}>Subagents · {view.delegations.length}</Text>
      <Text style={styles.listMeta}>{childApproval ? 'Review approval' : 'View activity'} ›</Text>
    </Pressable> : null}
    {error || view.error ? <ErrorText message={error || view.error || ''} style={{ marginHorizontal: 10 }} /> : null}
    {blank ? <Pressable accessible={false} style={styles.empty} onPress={Keyboard.dismiss}>
      <Text style={styles.brand}>Agent</Text>
      <Text style={styles.emptyText}>{!model ? 'Choose a model to start.' : !workspace
        ? `Choose a folder on ${hostName} for the agent to work in.`
        : `Describe a task. It runs on ${hostName}, in ${folderName(workspace)}.`}</Text>
      {!model && !busy ? <Action label="Choose model" onPress={() => setSheet('models')} /> : null}
      {model && !workspace && !busy ? <Action label="Choose folder" onPress={() => { setFolder(''); setSheet('workspace'); }} /> : null}
    </Pressable> : <View style={styles.flex}>
      <ScrollView style={styles.flex} contentContainerStyle={styles.messages} ref={scroll}
        onContentSizeChange={() => { if (follower.following()) scroll.current?.scrollToEnd({ animated: false }); }}
        scrollEventThrottle={64} onScroll={({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) => {
          follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height });
          const nextBottom = follower.following();
          setAtBottom(prev => prev === nextBottom ? prev : nextBottom);
        }} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
        {rows.map((row) => {
          if (row.kind === 'tool') {
            const group = groups.get(row.key);
            if (!group) return null;
            const latest = group.at(-1)!;
            return <ToolBar key={row.key} label={latest.tool + ' · ' + latest.status} count={group.length}>
              {group.map((entry, idx) => <ToolRow key={`${row.key}-${idx}-${entry.toolCallId}`} entry={entry} />)}
            </ToolBar>;
          }
          const message = row.message;
          if (message.role === 'user') {
            return <View key={row.key} style={styles.userBubble}><Text selectable style={styles.body}>{message.text}</Text></View>;
          }
          if (message.role === 'system') return <Text key={row.key} style={styles.listMeta}>{message.text}</Text>;
          if (message.role !== 'assistant') return null;
          const reasoning = thoughts.get(row.key);
          if (!reasoning && !message.text.trim() && !message.error) return null;
          return <View key={row.key} style={styles.assistant}>
            {reasoning ? <Reasoning text={reasoning} /> : null}
            {message.text.trim() ? <Markdown text={message.text} /> : null}
            {message.error ? <Text selectable style={styles.error}>{message.error}</Text> : null}
          </View>;
        })}
        <Reasoning live text={view.reasoning} />
        {view.streaming ? <View style={styles.assistant}><Markdown text={view.streaming} /></View> : null}
        {view.approvals.map((approval) =>
          <ApprovalCard key={approval.id} approval={approval} busy={deciding}
            reviewNote={view.timeline.findLast(entry =>
              (entry.approvalId === approval.id || (!entry.approvalId && entry.tool === approval.tool))
              && (entry.status === 'reviewing' || entry.status === 'awaiting-approval'))?.reviewNote}
            onDecide={(...args) => void decide(...args)} />)}
        {view.summary && !view.running ? <Text style={styles.listMeta}>Done · {summaryLine(view.summary)}</Text> : null}
        {unfinished ? <View style={{ gap: 6, alignItems: 'flex-start' }}>
          <Text style={styles.listMeta}>{view.error ? 'This task stopped before it finished.'
            : 'This task was interrupted before it finished.'}</Text>
          <Action label="Continue" quiet onPress={() => void resume()} />
        </View> : null}
        <Queued messages={queued} onSendNow={watch && !watch.stopping ? index => void stop(true, index) : undefined} onRemove={(index) => setQueue(queued.filter((_, at) => at !== index))} />
      </ScrollView>
      {!atBottom ? <View pointerEvents="box-none" style={{ position: 'absolute', left: 0, right: 0, bottom: 10, alignItems: 'center' }}>
        <Pressable accessibilityRole="button" accessibilityLabel="Go to bottom" onPress={() => {
          followBottom();
          scroll.current?.scrollToEnd({ animated: true });
        }} style={{
          flexDirection: 'row', alignItems: 'center', gap: 6, paddingHorizontal: 14, paddingVertical: 7,
          borderRadius: 999, backgroundColor: palette.raised, borderWidth: 1, borderColor: palette.line,
        }}>
          <ArrowDown size={14} color={palette.text} />
          <Text style={[styles.listMeta, { color: palette.text, fontWeight: '600' }]}>Go to bottom</Text>
        </Pressable>
      </View> : null}
    </View>}
    {watch && view.running && text.trim() && !watch.stopping ?
      <Action label="Interrupt and send" quiet onPress={() => void stop(true)} /> : null}
    {status ? <Busy inline label={status} /> : null}
    <View style={styles.composer}>
      {voiceHost ? <VoiceButton host={voiceHost} mode="dictate" insert={words => setText(old => [old, words].filter(Boolean).join(' '))} /> : null}
      <TextInput accessibilityLabel="Task" placeholder={`Give ${hostName} a task`}
        style={styles.composeInput} value={text} onChangeText={setText} multiline />
      {view.running ? <Pressable accessibilityRole="button" accessibilityLabel="Stop" hitSlop={6} style={styles.send} onPress={() => void stop()}>
        <Square size={15} color={palette.onAccent} fill={palette.onAccent} /></Pressable> : null}
      {!view.running || text.trim() ? <Pressable accessibilityRole="button" accessibilityLabel={locked ? 'Queue task' : 'Send'} hitSlop={6}
        disabled={runningElsewhere || !text.trim()} style={[styles.send, (runningElsewhere || !text.trim()) && styles.disabled]} onPress={submit}>
        <ArrowUp size={21} color={palette.onAccent} /></Pressable> : null}
    </View>

    {(() => {
      const selectedChild = selectedChildId
        ? view.delegations.find(d => d.childSessionId === selectedChildId) ?? null
        : null;
      const sheetTitle = selectedChild ? (selectedChild.name || subagentName(selectedChild.childSessionId)) : 'Subagents';
      return <Sheet title={sheetTitle} visible={showTeam} onClose={() => { setShowTeam(false); setSelectedChildId(null); }}>
        {selectedChild && active ? (
          <ChildDetail
            child={selectedChild}
            api={api}
            parent={active.id}
            controls={!!capabilities?.delegation_controls}
            live={watch?.session === active.id && watch.run === selectedChild.parentRunId && !watch.stopping}
            onBack={() => setSelectedChildId(null)}
          />
        ) : (
          <ScrollView contentContainerStyle={{ gap: 10, padding: 16 }}>
            {active && view.delegations.map((child, index) =>
              <View key={child.childSessionId} style={{ gap: 6 }}>
                {view.delegations[index - 1]?.parentRunId !== child.parentRunId ?
                  <Text style={styles.listMeta}>{watch?.run === child.parentRunId ? 'Current run' : 'Run ' + child.parentRunId.slice(0, 8)}</Text> : null}
                <ChildCard
                  child={child}
                  live={watch?.session === active.id && watch.run === child.parentRunId && !watch.stopping}
                  onOpen={() => setSelectedChildId(child.childSessionId)}
                />
              </View>)}
          </ScrollView>
        )}
      </Sheet>;
    })()}

    <Sheet title="Agent model" visible={sheet === 'models'} onClose={() => setSheet(null)}>
      <ScrollView>
        {models.length === 0 ? <Text style={[styles.emptyText, { padding: 18 }]}>
          No chat models on this host. Add one on the host, then refresh.</Text> : null}
        {models.map(({ id }) => <Pressable key={id} accessibilityRole="button" accessibilityState={{ selected: id === model }}
          style={[styles.listItem, id === model && styles.listItemOn]} onPress={() => void chooseModel(id)}>
          <SelectionMark selected={id === model} />
          <Text style={styles.listText}>{modelName(id)}</Text>
        </Pressable>)}
        <View style={{ padding: 18 }}><Action label="Refresh" quiet disabled={!!busy} onPress={() => void refresh()} /></View>
      </ScrollView>
    </Sheet>

    <Sheet title="Folder on the host" visible={sheet === 'workspace'} onClose={() => setSheet(null)}>
      <ScrollView keyboardShouldPersistTaps="handled" contentContainerStyle={{ paddingHorizontal: 18, gap: 10 }}>
        <Text style={styles.listMeta}>
          The agent reads, writes and runs commands inside this folder on {hostName}. A paired device can only use a
          folder that was already opened in Agent mode on the host.</Text>
        <TextInput accessibilityLabel="Folder path" placeholder="/Users/you/project"
          autoCapitalize="none" autoCorrect={false} style={[styles.input, styles.mono, { fontSize: 14 }]}
          value={folder} onChangeText={setFolder} onSubmitEditing={() => void chooseWorkspace(folder)} />
        {error ? <Text selectable accessibilityRole="alert" style={styles.error}>{error}</Text> : null}
        <Action label={busy || 'Use this folder'} disabled={!folder.trim() || !!busy} onPress={() => void chooseWorkspace(folder)} />
        {folders.length ? <Text style={styles.section}>Used before</Text> : null}
        {folders.map((path) => <Pressable key={path} accessibilityRole="button" accessibilityState={{ selected: path === workspace }} style={[styles.listItem, { paddingHorizontal: 0 }]}
          onPress={() => void chooseWorkspace(path)}>
          <SelectionMark selected={path === workspace} />
          <Text numberOfLines={2} style={[styles.mono, styles.flex]}>{path}</Text>
        </Pressable>)}
      </ScrollView>
    </Sheet>

    <Sheet title="Permissions" visible={sheet === 'mode'} onClose={() => setSheet(null)}>
      <ScrollView>
        {modes.map((option) => <Pressable key={option} accessibilityRole="button" accessibilityState={{ selected: option === mode }}
          style={[styles.listItem, option === mode && styles.listItemOn]} onPress={() => void chooseMode(option)}>
          <SelectionMark selected={option === mode} />
          <View style={styles.flex}>
            <Text style={styles.listText}>{PERMISSION_LABELS[option].title}</Text>
            <Text style={styles.listMeta}>{PERMISSION_LABELS[option].detail}</Text>
          </View>
        </Pressable>)}
        <Text style={[styles.listMeta, { paddingHorizontal: 18, paddingTop: 8 }]}>
          Skipping permissions and unprompted host actions can only be turned on from the host itself.</Text>
      </ScrollView>
    </Sheet>

    <Sheet title={`Tools · ${enabledCount} of ${offered.length} on`} visible={sheet === 'tools'} onClose={() => setSheet(null)}>
      <ScrollView>
        <View style={[styles.row, { paddingHorizontal: 18, paddingBottom: 8 }]}>
          {!active && (['light', 'heavy'] as const).map(id => {
            const matchId = capabilities?.runtimes?.find(r => r.available && (
              id === 'light' ? (r.id === 'light' || r.id === 'simple') : (r.id === 'heavy' || r.id === 'powerful')
            ))?.id as Draft['runtime'] | undefined;
            return matchId ?
              <Action key={id} label={id === 'light' ? 'Light' : 'Heavy'} quiet={runtime !== matchId && runtime !== id}
                disabled={!!busy} onPress={() => setDraft(current => ({ ...current, runtime: matchId,
                  tools: current.tools?.filter(name => selectableTools(catalog, null, matchId).some(t => t.name === name)) ?? null }))} />
              : null;
          })}
          {capabilities?.runtimes?.some(r => (r.id === 'heavy' || r.id === 'powerful') && r.available) ?
            <Text style={styles.listMeta}>{active && (runtime === 'light' || runtime === 'simple') ? 'Start a new Heavy task to use Git and extra host tools.'
              : 'Heavy tasks add Git and host-enabled extra tools.'}</Text> : null}
          <Action label="All" quiet disabled={!!busy} onPress={() => void setTools(offered.map((tool) => tool.name))} />
          <Action label="None" quiet disabled={!!busy} onPress={() => void setTools([])} />
        </View>
        {offered.map((tool) => <Pressable key={tool.name} accessibilityRole="switch" disabled={!!busy}
          accessibilityState={{ checked: isOn(tool.name) }} style={styles.listItem} onPress={() => toggleTool(tool.name)}>
          <SelectionMark selected={isOn(tool.name)} />
          <View style={styles.flex}>
            <Text style={styles.listText}>{tool.label || tool.name}  <Text style={styles.listMeta}>{tool.risk}</Text></Text>
            {tool.description ? <Text numberOfLines={2} style={styles.listMeta}>{tool.description}</Text> : null}
          </View>
        </Pressable>)}
      </ScrollView>
    </Sheet>

    <Modal transparent visible={showDrawer} animationType="fade" onRequestClose={() => setShowDrawer(false)}
      onDismiss={() => { const next = leaveRef.current; leaveRef.current = null; next?.(); }}>
      <View style={styles.backdrop}>
        <SafeAreaView style={styles.drawer}>
          <DrawerHeader subtitle={hostName + ' · Agent'} />
          <View style={{ paddingHorizontal: 18 }}><Action label="New task" disabled={navLocked} onPress={newTask} /></View>
          <Text style={[styles.section, { paddingHorizontal: 18 }]}>Tasks</Text>
          <ScrollView style={styles.flex}>
            {busy === 'Refreshing…' ? <ActivityIndicator color={palette.accent} /> : null}
            {sessions.length === 0 && !busy ? <Text style={[styles.listMeta, { padding: 18 }]}>
              No tasks from this device yet.</Text> : null}
            {sessions.map((session) => <Pressable key={session.id} accessibilityRole="button" disabled={navLocked}
              style={[styles.listItem, styles.drawerItem, { paddingHorizontal: 10, paddingVertical: 4 }, session.id === active?.id && styles.listItemOn]}
              onPress={() => void openSession(session)}>
              <View style={styles.flex}>
                <Text numberOfLines={1} style={styles.listText}>{session.title}</Text>
                <Text numberOfLines={1} style={styles.listMeta}>
                  {session.workspace_path ? folderName(session.workspace_path) : 'No folder'} · {session.id === active?.id && !view.running && view.summary ? 'Completed'
                    : session.id === active?.id && runningElsewhere ? 'Running elsewhere'
                    : cutShort.current.has(session.id) ? 'Interrupted'
                    : runStatusLabel(session.last_run_status)}</Text>
              </View>
              <IconButton icon={Trash2} label={`Delete ${session.title}`} disabled={navLocked || (session.id === active?.id && view.running)} onPress={() => removeSession(session)} />
            </Pressable>)}
          </ScrollView>
          <View style={styles.drawerLinks}>
            <DrawerLink icon={MessagesSquare} label="Chat" onPress={() => { leaveRef.current = onOpenChat; setShowDrawer(false); }} />
            <DrawerLink icon={Settings2} label="Settings" onPress={() => { leaveRef.current = onOpenSettings; setShowDrawer(false); }} />
          </View>
        </SafeAreaView>
        <Pressable style={styles.flex} accessibilityLabel="Close tasks" onPress={() => setShowDrawer(false)} />
      </View>
    </Modal>
  </KeyboardScreen>;
}
