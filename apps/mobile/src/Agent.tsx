import { turnReasoning } from './turnReasoning.ts';
import { Ban, Bot, Check, ChevronDown, ChevronLeft, ChevronRight, Clock, Ellipsis, Folder, GitFork, Images, LockKeyhole, Menu, Monitor, Play, Redo2, RotateCw, ScanSearch, ShieldCheck, ShieldQuestion, SquarePen, TriangleAlert, Undo2, Users, Wrench, X } from 'lucide-react-native';
import { VoiceButton, type VoiceHost } from './Voice.tsx';
import { fetch } from 'expo/fetch';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator, Alert, AppState, FlatList, Image, Keyboard, Platform, Pressable, ScrollView, Text, View, useWindowDimensions,
} from 'react-native';
import { pickLibraryMedia } from './photos.ts';
import { photoProblem } from './media.ts';
import { LiveView } from './LiveView.tsx';
import { TaskMenu } from './TaskMenu.tsx';
import { WorktreePanel } from './WorktreePanel.tsx';
import { screenLink, screenNames, supportedScreens, type ScreenLink } from './agent/computer.ts';
import { AgentController } from './agent/controller.ts';
import { agentApi, type WorktreeReview } from './agent/rest.ts';
import {
  createTaskDrafts, isTaskImage, maxTaskImages, taskImageProblem, queuedTask, stillQueued, type QueuedTask, agentErrorText, applyEvent, argsPreview, followupState, emptyView, approvalFacts, PERMISSION_LABELS, permissionModesFor,
  CONTINUE_PROMPT, assistantText, isContextSummary, filterTasks, runIsActive, runWasInterrupted, defaultTools, editTools, selectableTools, subagentName, summaryLine, taskFolder, unsentPrompt, transcriptRows, viewFromDetail,
  type AgentApproval, type AgentRunSummary, type AgentCapabilities, type AgentPermissionMode, type AgentSessionSummary, type AgentTool,
  type Delegation, type AgentSessionDetail, type AgentView, type TimelineEntry,
} from './agent/state.ts';
import { daemonClient, DaemonError, UnreachableError, type Credential, type Model } from './api.ts';
import { withReconnect } from './reconnect.ts';
import { Markdown } from './Markdown.tsx';
import { useTheme } from './theme.ts';
import { chatModelDetail, isRemoteModel } from './hostModels.ts';
import { friendlyName } from './modelNames.ts';
import { SettingSwitch } from './SettingsUI.tsx';
import type { ItemRequest } from './navigation.ts';
import { DrawerSearch, WorkspaceDrawer, type Navigation } from './WorkspaceDrawer.tsx';
import { Glyph, Action, Badge, barTextScale, Busy, Composer, dragDismiss, EmptyState, ErrorText, errorText, Group, Header, IconButton, JumpToLatest, Transcript, useTranscriptScroll, useTranscriptDetails, Reasoning, Row, Segmented, SendButton, StopButton, ToolBar, KeyboardScreen, Queued, Sheet, TextInput, useStyles } from './ui.tsx';
import { runStatusLabel } from './errors.ts';

type Draft = { runtime?: 'light' | 'heavy' | 'simple' | 'powerful'; model: string; workspace: string; mode: AgentPermissionMode;
  tools: string[] | null; targets?: string[]; worktree?: boolean };

const folderName = (path: string) => path.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || path;

/** Shown in place of Agent when the paired key cannot use it. */
export function AgentUnavailable({ hostName, userName, onRetry, onBack }: {
  /** Set when the host's owner has Agent turned off for this phone's user, whatever the device was paired with. */
  hostName: string; userName?: string; onRetry?: () => void; onBack: () => void;
}) {
  const styles = useStyles();
  if (userName) return <View style={[styles.panel, styles.accessPanel]}>
    <Text accessibilityRole="header" style={styles.heading}>Agent is off for {userName} on {hostName}</Text>
    <Text style={styles.body}>
      Agent tasks read and change files and run commands on the host, so its owner decides who may run them.
      Chat and generation still work.</Text>
    <Text style={styles.body}>
      Ask the owner of {hostName} to enable Agent access for {userName} in Manage → Users &amp; Devices.
      If this device was paired without Agent, it also needs a new invite with “Agent” turned on.</Text>
    {onRetry ? <Action label="Check again" quiet onPress={onRetry} /> : null}
    <Action label="Back to chat" onPress={onBack} />
  </View>;
  return <View style={[styles.panel, styles.accessPanel]}>
    <Text style={styles.heading}>This device cannot run agent tasks on {hostName}</Text>
    <Text style={styles.body}>
      Agent tasks read and change files and run commands on the host, so the host has to allow them for each device.
      This device was paired without that permission.</Text>
    <Text style={styles.body}>
      On the host, open Manage → Connections → Invite Devices, create a new invite with “Agent” turned on, and pair this device again.</Text>
    <Action label="Back to chat" onPress={onBack} />
  </View>;
}

function ToolRow({ entry }: { entry: TimelineEntry }) {
  const styles = useStyles();
  const palette = useTheme();
  const [open, toggle] = useTranscriptDetails();
  const bad = entry.status === 'failed' || entry.status === 'denied';
  const StatusIcon = { running: Clock, reviewing: ScanSearch, 'awaiting-approval': ShieldQuestion, completed: Check, failed: X, denied: Ban }[entry.status];
  const state = {
    running: 'running', reviewing: 'checking', 'awaiting-approval': 'needs approval', completed: '', failed: 'failed',
    denied: 'denied',
  }[entry.status];
  return <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }} accessibilityLabel={`${entry.tool} ${state}`} style={styles.card}
    onPress={toggle}>
    <View style={[styles.row, { flexWrap: 'nowrap' }]}>
      <Glyph icon={StatusIcon} size={16} color={bad ? palette.danger : entry.status === 'completed' ? palette.success : palette.accent} />
      <Text numberOfLines={open ? 6 : 1} style={[styles.mono, styles.flex]}>
        <Text style={{ color: palette.text, fontWeight: '700' }}>{entry.tool}</Text>
        {'  '}{argsPreview(entry.tool, entry.args)}</Text>
      <Text style={[styles.listMeta, bad && { color: palette.danger }]}>
        {entry.environment === 'host' ? 'host' : 'sandbox'}{state ? ` · ${state}` : ''}</Text>
    </View>
    {entry.reviewNote ? <Text style={styles.listMeta}>{entry.reviewNote}</Text> : null}
    {open ? <>
      <Text selectable style={[styles.mono, styles.code]}>{JSON.stringify(entry.args, null, 2)}</Text>
      {entry.error ? <Text selectable style={[styles.mono, styles.code, { color: palette.danger }]}>{entry.error}</Text> : null}
      {entry.output ? <Text selectable style={[styles.mono, styles.code]}>{entry.output}</Text> : null}
      {entry.truncated ? <Text style={styles.listMeta}>The host supplied a shortened result.</Text> : null}
      {entry.changedPaths?.length ? <Text style={styles.listMeta}>Changed: {entry.changedPaths.join(', ')}</Text> : null}
      {entry.sandbox && !entry.sandbox.isolated ? <Text style={styles.listMeta}>{entry.sandbox.detail}</Text> : null}
    </> : null}
  </Pressable>;
}

/** Render only data images from the transcript. Never make an external request for a task attachment. */
function TaskImages({ images, remove }: { images: string[]; remove?: (index: number) => void }) {
  const styles = useStyles();
  const [preview, setPreview] = useState<string | null>(null);
  return <ScrollView horizontal keyboardShouldPersistTaps="handled" contentContainerStyle={{ gap: 8, paddingVertical: 4 }}>
    {images.map((uri, index) => isTaskImage(uri) ?
      <View key={index} style={{ padding: 3 }}>
        <Pressable accessibilityRole="button" accessibilityLabel={'View image ' + (index + 1)} onPress={() => setPreview(uri)}>
          <Image source={{ uri }} style={{ width: remove ? 64 : 108, height: remove ? 64 : 108, borderRadius: 12 }} />
        </Pressable>
        {remove ? <View style={{ position: 'absolute', right: 0, top: 0 }}>
          <IconButton filled size={15} icon={X} label={'Remove image ' + (index + 1)} onPress={() => remove(index)} />
        </View> : null}
      </View> : null)}
    {preview ? <Sheet title="Task image" visible onClose={() => setPreview(null)}>
      <View style={styles.sheetBody}><Image source={{ uri: preview }} resizeMode="contain" style={{ width: '100%', height: 360 }} /></View>
    </Sheet> : null}
  </ScrollView>;
}

function RunReport({ summary }: { summary: AgentRunSummary }) {
  const styles = useStyles();
  const palette = useTheme();
  const [open, toggle] = useTranscriptDetails();
  const title = summaryLine(summary);
  if (!title) return null;
  const details: [string, string[]][] = [
    ['Files changed', summary.filesChanged], ['Commands', summary.commandsRun],
    ['Host actions', summary.hostActions], ['Approvals', summary.approvals ?? []], ['Failures', summary.failures],
  ];
  const approved = summary.approvalsAutoApproved ?? 0;
  if (approved) details.push(['Automatically approved', [String(approved)]]);
  if (!details.some(([, items]) => items.length)) return <Text style={styles.listMeta}>{title}</Text>;
  return <View style={{ gap: 8 }}>
    <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }}
      onPress={toggle} style={[styles.inline, { minHeight: 40 }]}>
      <Glyph icon={summary.failures.length ? TriangleAlert : Check} size={16}
        color={summary.failures.length ? palette.danger : palette.success} />
      <Text style={[styles.listMeta, styles.flex]}>{title}</Text>
      <Glyph icon={open ? ChevronDown : ChevronRight} size={16} />
    </Pressable>
    {open && details.map(([heading, items]) => items.length ? <View key={heading} style={{ gap: 4 }}>
      <Text style={styles.label}>{heading}</Text>
      <Text selectable style={[styles.mono, styles.code]}>{items.join('\n')}</Text>
    </View> : null)}
  </View>;
}

function ContextSummary({ text }: { text: string }) {
  const styles = useStyles();
  const [shown, toggle] = useTranscriptDetails();
  return <View style={{ gap: 6 }}>
    <Pressable accessibilityRole="button" accessibilityState={{ expanded: shown }} hitSlop={6}
      style={styles.inline} onPress={toggle}>
      <Text style={styles.listMeta}>Context compacted</Text>
      <Glyph icon={shown ? ChevronDown : ChevronRight} size={16} />
    </Pressable>
    {shown ? <Text selectable style={styles.listMeta}>{text}</Text> : null}
  </View>;
}

/** Draft edits and streamed tokens leave the saved transcript untouched. */
const TaskTranscript = memo(function TaskTranscript({ rows, openLive }: {
  rows: ReturnType<typeof transcriptRows>; openLive: (link?: ScreenLink) => void;
}) {
  const styles = useStyles();
  const thoughts = turnReasoning(rows, row => row.kind === 'message' ? {
    key: row.key, role: row.message.role,
    reasoning: row.message.role === 'assistant' ? row.message.reasoning : undefined,
  } : undefined);
  const groups = new Map<string, TimelineEntry[]>();
  let group: TimelineEntry[] | undefined;
  let screen: { group: TimelineEntry[]; link: ScreenLink } | undefined;
  for (const row of rows) {
    if (row.kind === 'message') {
      group = undefined;
    } else {
      if (!group) groups.set(row.key, group = []);
      group.push(row.entry);
      if (row.entry.tool === 'computer_use' && row.entry.status === 'completed') {
        const link = screenLink(row.entry.args);
        screen = link ? { group, link } : undefined;
      }
    }
  }
  return <>{rows.map((row) => {
    if (row.kind === 'tool') {
      const group = groups.get(row.key);
      if (!group) return null;
      const latest = group.at(-1)!;
      const name = latest.tool === 'computer_use' ? 'Computer Use' : latest.tool;
      const link = screen?.group === group ? screen.link : null;
      return <ToolBar key={row.key} failed={group.some(e => e.status === 'failed' || e.status === 'denied')}
        shortcut={link ? <Action small quiet icon={Monitor} label="Live View" onPress={() => openLive(link)} /> : null}
        label={latest.status === 'completed' ? name : `${name}  ·  ${latest.status.replace('-', ' ')}`} count={group.length}>
        {group.map((entry, idx) => <ToolRow key={`${row.key}-${idx}-${entry.toolCallId}`} entry={entry} />)}
      </ToolBar>;
    }
    const message = row.message;
    if (message.role === 'user') {
      return <View key={row.key} style={styles.userBubble}>
        {Array.isArray(message.images) && message.images.length ? <TaskImages images={message.images} /> : null}
        {message.text ? <Text selectable style={styles.body}>{message.text}</Text> : null}
      </View>;
    }
    if (message.role === 'system') {
      return isContextSummary(message)
        ? <ContextSummary key={row.key} text={message.text} />
        : <Text key={row.key} style={styles.listMeta}>{message.text}</Text>;
    }
    if (message.role !== 'assistant') return null;
    const reasoning = thoughts.get(row.key);
    const text = assistantText(message.text);
    if (!reasoning && !text && !message.error) return null;
    return <View key={row.key} style={styles.assistant}>
      {reasoning ? <Reasoning text={reasoning} /> : null}
      {text ? <Markdown text={text} /> : null}
      {message.error ? <Text selectable style={styles.error}>{message.error}</Text> : null}
    </View>;
  })}</>;
});

function ApprovalCard({ approval, busy, reviewNote, onDecide }: {
  approval: AgentApproval; busy: boolean; reviewNote?: string;
  onDecide: (approval: AgentApproval, decision: 'approve' | 'deny', scope?: 'once' | 'session') => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const elevation = approval.elevation;
  const { host, facts } = approvalFacts(approval);
  const allowSession = () => {
    const allow = () => onDecide(approval, 'approve', 'session');
    if (approval.tool !== 'computer_use') return allow();
    Alert.alert('Allow Computer Use for this task?',
      'The agent can control enabled screens and send screenshots to the model without asking again for this task.', [
        { text: 'Cancel', style: 'cancel' }, { text: 'Allow for this task', onPress: allow },
      ]);
  };
  // The command has its own block below, so the title does not spell it out as well.
  const command = elevation.proposed_command;
  const title = command ? approval.summary.replace('`' + command + '`', () => 'this command') : approval.summary;
  return <View accessibilityRole="alert" style={[styles.card, { borderColor: host ? palette.danger : palette.accent, gap: 12 }]}>
    <View style={[styles.inline, { gap: 10, alignItems: 'flex-start' }]}>
      <Glyph icon={host ? TriangleAlert : LockKeyhole} size={20} color={host ? palette.danger : palette.accent} />
      <View style={[styles.flex, { gap: 3 }]}>
        <Text style={[styles.body, { fontWeight: '600' }]}>{title}</Text>
        {elevation.reason && elevation.reason !== approval.summary ? <Text style={styles.listMeta}>{elevation.reason}</Text> : null}
      </View>
    </View>
    {command ? <Text selectable accessibilityLabel={`Command: ${command}`}
      style={[styles.mono, styles.code, { color: palette.text }]}>{command}</Text> : null}
    <View style={{ gap: 6 }}>
      {facts.map(([label, value, warn]) => <View key={label} style={{ flexDirection: 'row', gap: 10 }}>
        <Text style={[styles.listMeta, { width: 86 }]}>{label}</Text>
        <Text selectable style={[styles.listMeta, styles.flex, { color: warn ? palette.danger : palette.soft }]}>{value}</Text>
      </View>)}
    </View>
    {!host && !approval.sandbox.isolated ? <Text style={[styles.listMeta, { color: palette.danger }]}>{approval.sandbox.detail}</Text> : null}
    {reviewNote ? <View style={styles.inline}>
      <ActivityIndicator size="small" color={palette.accent} />
      <Text style={[styles.listMeta, styles.flex]}>{reviewNote}</Text>
    </View> : null}
    <View style={{ gap: 8 }}>
      <View style={{ flexDirection: 'row', gap: 8 }}>
        <View style={styles.flex}><Action label="Deny" danger disabled={busy} onPress={() => onDecide(approval, 'deny')} /></View>
        <View style={styles.flex}><Action label="Allow once" disabled={busy} onPress={() => onDecide(approval, 'approve', 'once')} /></View>
      </View>
      {approval.allow_session_scope
        ? <Action label="Allow for this session" quiet disabled={busy} onPress={allowSession} /> : null}
    </View>
  </View>;
}

function ChildCard({ child, live, onOpen }: {
  child: Delegation; live: boolean; onOpen: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const { childSessionId: id, status, report } = child;
  const review = child.recoveryState === 'needs-review';
  const running = live && !review && ['queued', 'running', 'awaiting-approval'].includes(status);
  const pending = running && (status === 'awaiting-approval' || child.approvalId || child.approvals?.length);
  const title = child.name || subagentName(id);
  const latest = child.toolActivity?.at(-1);
  return <Pressable accessibilityRole="button" style={styles.card} onPress={onOpen}>
    <View style={[styles.row, { flexWrap: 'nowrap' }]}>
      <Text numberOfLines={1} style={[styles.listText, { fontWeight: '600' }]}>{title}</Text>
      <Badge label={review ? 'Needs review on host' : pending ? 'Needs approval' : status} tone={review || child.error ? 'danger' : running ? 'accent' : 'plain'} />
      <Glyph icon={ChevronRight} size={16} color={palette.muted} />
    </View>
    <Text style={styles.listMeta} numberOfLines={1}>
      {[child.role, child.model && friendlyName(child.model)].filter(Boolean).join(' · ')}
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
  return <ScrollView keyboardShouldPersistTaps="handled" nestedScrollEnabled contentContainerStyle={styles.sheetBody}>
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
        value={message} editable={!busy} onChangeText={setMessage} multiline style={styles.input} />
      <Action label="Queue guidance" disabled={busy || !message.trim()} onPress={() => void act(async () => {
        await api.manageChild(parent, child.parentRunId, id, { action: 'message', ...(run ? { childRunId: run } : {}), message: message.trim() });
        setMessage('');
      }, 'Queued for the next turn. Pending approvals still need a decision.')} />
    </> : null}
    <View style={styles.row}>
      <Action small icon={RotateCw} label="Refresh" quiet disabled={busy} onPress={() => { setError(''); refresh(n => n + 1); }} />
      {running && (controls || run) ? <Action small label="Stop subagent" danger disabled={busy} onPress={stopChild} /> : null}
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
      const text = assistantText(msg.text);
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

export function Agent({ chatModel, voiceHost, credential, hostName, visible = true, modelsRevision = 0, onOpenHostModels, requestedSession, onBackgroundComplete, onUnauthorized, navigation }: {
  chatModel: string; voiceHost?: VoiceHost;
  credential: Credential; hostName: string;
  visible?: boolean; modelsRevision?: number; onOpenHostModels?: () => void;
  requestedSession?: ItemRequest | null;
  onBackgroundComplete?: (notice: { title: string; body: string; sessionId: string }) => void;
  onUnauthorized: (error: unknown) => void;
  navigation: Navigation;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const api = useMemo(() => agentApi(fetch, credential),
    [credential.origin, credential.apiKey, credential.instanceId, credential.certificateSha256]);
  const host = useMemo(() => daemonClient(fetch, credential), [credential]);
  const modelRequest = useRef(0);
  const [readingModels, setReadingModels] = useState(false);
  const [modelError, setModelError] = useState('');
  const openingLibrary = useRef(false);
  const [view, setView] = useState<AgentView>(emptyView);
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
  const [active, setActive] = useState<AgentSessionSummary | null>(null);
  const [runningElsewhere, setRunningElsewhere] = useState(false);
  const [draft, setDraft] = useState<Draft>({ model: '', workspace: '', mode: 'ask', tools: null });
  const [models, setModels] = useState<Model[]>([]);
  const [catalog, setCatalog] = useState<AgentTool[]>([]);
  const [capabilities, setCapabilities] = useState<AgentCapabilities | null>(null);
  const [sheet, setSheet] = useState<'models' | 'workspace' | 'mode' | 'tools' | null>(null);
  const [reloadTools, setReloadTools] = useState(0);
  const [readingTools, setReadingTools] = useState(false);
  const [toolsError, setToolsError] = useState('');
  const [live, setLive] = useState<{ link?: ScreenLink } | null>(null);
  const openLive = useCallback((link?: ScreenLink) => {
    Keyboard.dismiss();
    setLive({ link });
  }, []);
  const [isolateFolder, setIsolateFolder] = useState(false);
  const [showTeam, setShowTeam] = useState(false);
  const [selectedChildId, setSelectedChildId] = useState<string | null>(null);
  const [showDrawer, setShowDrawer] = useState(false);
  const [menu, setMenu] = useState<AgentSessionSummary | null>(null);
  const [taskQuery, setTaskQuery] = useState('');
  const taskList = useRef<FlatList<AgentSessionSummary>>(null);
  useEffect(() => {
    if (showDrawer) taskList.current?.scrollToOffset({ offset: 0, animated: false });
  }, [showDrawer, taskQuery]);
  const [listError, setListError] = useState('');
  const [listLoading, setListLoading] = useState(false);
  const drawerRead = useRef<AbortController | null>(null);
  const listRevision = useRef(0);
  function cancelDrawerRead() {
    drawerRead.current?.abort();
    drawerRead.current = null;
    setListLoading(false);
  }
  function closeDrawer() {
    setMenu(null);
    cancelDrawerRead();
    setShowDrawer(false);
    setTaskQuery('');
  }
  useEffect(() => {
    if (!visible && showDrawer) closeDrawer();
  }, [visible, showDrawer]);
  const [text, setText] = useState('');
  const [images, setImages] = useState<string[]>([]);
  const attached = useRef(images);
  attached.current = images;
  const [attaching, setAttaching] = useState(false);
  const typed = useRef(text);
  typed.current = text;
  const [taskDrafts] = useState(createTaskDrafts);
  const [folder, setFolder] = useState('');
  const [toolsWidth, setToolsWidth] = useState(0);
  const { fontScale } = useWindowDimensions();
  const [sharedFolders, setSharedFolders] = useState<string[] | null>(null);
  const [folderError, setFolderError] = useState('');
  const [reloadFolders, setReloadFolders] = useState(0);
  const [busy, setBusy] = useState('Refreshing…');
  const [error, setError] = useState('');
  const [deciding, setDeciding] = useState(false);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const activeTitleRef = useRef('');
  activeTitleRef.current = active?.title ?? '';
  const onBackgroundCompleteRef = useRef(onBackgroundComplete);
  onBackgroundCompleteRef.current = onBackgroundComplete;
  const watchedJob = useRef<string | null>(null);
  const activeId = useRef<string | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      drawerRead.current?.abort();
      if (watchedJob.current) cancelCompletionNotice(watchedJob.current);
    };
  }, []);
  const requestTop = useRef(0);
  const transcript = useTranscriptScroll();
  const { atBottom, followBottom, jump } = transcript;
  const controller = useMemo(() => new AgentController(fetch, credential, (sessionId, event) => {
    if (sessionId === activeId.current) setView((current) => applyEvent(current, event));
  }), [credential]);
  useEffect(() => () => controller.dispose(), [controller]);
  // A host run outlives this screen. Only its event subscription belongs to the phone.
  const [watch, setWatch] = useState<{ session: string; run: string; after: number; stopping?: boolean } | null>(null);
  const watchRef = useRef(watch);
  watchRef.current = watch;
  const starting = useRef<{ session: string; stopping: boolean } | null>(null);
  const suspended = useRef(false);
  const inactiveAt = useRef<number | null>(null);
  const resyncGeneration = useRef(0);
  const resyncController = useRef<AbortController | null>(null);
  const cancelResync = () => {
    resyncGeneration.current += 1;
    resyncController.current?.abort();
  };
  const followRun = (session: string, run: string, stopping = false) => {
    allowCompletionNotice();
    setRunningElsewhere(false);
    cutShort.current.delete(session);
    setView(current => ({ ...current, running: true, progress: '', error: '', summary: null }));
    setSessions(current => current.map(item => item.id === session ? { ...item, last_run_status: 'running' } : item));
    watchRef.current = { session, run, after: 0, stopping };
    setWatch(watchRef.current);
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
          if (event.type === 'message-committed') settleQueue([event.message]);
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
        settleQueue(detail.messages.map(record => record.payload));
        const nextLive = allRuns.find(item => item.id !== run && runIsActive(item.status));
        if (nextLive) {
          setView(viewFromDetail(detail));
          followRun(session, nextLive.id);
          return;
        }
        const terminal = followupState(record.status, !!watchRef.current?.stopping, queue.current.length, record.error);
        if (!terminal.proceed) unsend();
        setView(current => ({
          ...viewFromDetail(detail),
          delegations: detail.delegations ?? current.delegations,
          summary: detail.lastRunSummary === undefined ? current.summary : detail.lastRunSummary,
          error: terminal.error,
        }));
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
          { screen: 'agent', targetId: session, account: navigation.account },
        );
      } else if (state === 'active' && watchedJob.current) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
    });
    void connect();
    return () => { isLive = false; listener.remove(); disconnect(); };
  }, [api, watch, navigation.account]);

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

    const revision = ++listRevision.current;
    void withReconnect({
      attempt: () => api.sessions(signal),
      transient: retryable,
      wanted,
    }).then(stored => {
      if (wanted() && listRevision.current === revision) setSessions(stored);
    }, () => undefined);

    const id = activeId.current;
    if (!id) return;
    const priorWatch = watchRef.current;
    // A start awaiting its first acknowledgement or a legacy run still has
    // a local owner. A foreground read must not unlock its composer early.
    if (!priorWatch && view.running) return;
    if (priorWatch?.session === id) {
      setView(current => ({ ...current, progress: 'Reconnecting to task…' }));
    }
    void withReconnect({
      attempt: () => api.snapshot(id, signal),
      transient: retryable,
      wanted: () => wanted() && activeId.current === id,
    }).then(({ detail, runs: allRuns, liveRun: live }) => {
      if (!wanted() || activeId.current !== id) return;
      replace(detail.session);
      settleQueue(detail.messages.map(record => record.payload));
      checkStart(detail, allRuns);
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
      setRunningElsewhere(runIsActive(detail.session.last_run_status));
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
          summary: detail.lastRunSummary === undefined ? current.summary : detail.lastRunSummary,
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
  const worktree = active?.runtime_metadata?.worktree;
  const listingFolders = capabilities?.workspace_listing === true;
  useEffect(() => {
    if (!visible || sheet !== 'workspace' || worktree || !listingFolders) return;
    const reader = new AbortController();
    setSharedFolders(null);
    setFolderError('');
    void api.workspaces(reader.signal).then(paths => {
      if (!reader.signal.aborted) setSharedFolders(paths);
    }, cause => {
      if (reader.signal.aborted) return;
      if (refused(cause)) onUnauthorized(cause);
      setFolderError(errorText(cause));
    });
    return () => reader.abort();
  }, [api, visible, sheet, worktree, listingFolders, reloadFolders]);
  // A host owner can enable or withdraw paired Computer Use while this task stays open.
  // Refresh the tool list independently of the draft, transcript and model selection.
  useEffect(() => {
    if (!visible || sheet !== 'tools') return;
    const reader = new AbortController();
    setReadingTools(true);
    setToolsError('');
    void Promise.all([api.tools(reader.signal), api.capabilities(reader.signal)]).then(([tools, limits]) => {
      if (reader.signal.aborted) return;
      setCatalog(tools);
      setCapabilities(limits);
    }, cause => {
      if (reader.signal.aborted) return;
      if (refused(cause)) onUnauthorized(cause);
      setToolsError(errorText(cause));
    }).finally(() => {
      if (!reader.signal.aborted) setReadingTools(false);
    });
    return () => reader.abort();
  }, [api, visible, sheet, reloadTools]);
  const workspace = active ? active.workspace_path ?? '' : draft.workspace;
  const mode = active?.permission_mode ?? draft.mode;
  const runtime = active?.runtime_id ?? draft.runtime ?? capabilities?.default_runtime_id;
  const offered = useMemo(() => selectableTools(catalog, active?.enabled_tools, runtime, capabilities),
    [catalog, active?.enabled_tools, runtime, capabilities]);
  const defaults = useMemo(() => defaultTools(catalog, runtime, capabilities, mode), [catalog, runtime, capabilities, mode]);
  const enabled = (active ? active.enabled_tools : draft.tools) ?? defaults;
  const supported = capabilities?.computer_use_supported_targets;
  const screenTargets = supportedScreens(supported);
  const targets = ((active ? active.runtime_metadata?.computer_use_targets : draft.targets)
    ?? capabilities?.computer_use_targets ?? screenTargets).filter(name => !supported || supported.includes(name));
  const sandboxOnly = mode === 'sandbox-only';
  const editableTools = sandboxOnly ? offered.filter(tool => tool.name !== 'computer_use') : offered;
  const isOn = (name: string) => enabled.includes(name) && !(sandboxOnly && name === 'computer_use');
  const enabledCount = offered.filter((tool) => isOn(tool.name)).length;
  const locked = view.running || !!watch || !!busy;
  // Host-owned runs outlive this screen, so switching tasks or starting a new task stays unlocked.
  const navLocked = !!busy || attaching || deciding || (view.running && !watch);
  // Tasks sent while the agent is working; they run in order once it is done.
  const [queued, setQueued] = useState<QueuedTask[]>([]);
  const queue = useRef<QueuedTask[]>([]);
  const setQueue = (next: QueuedTask[]) => { queue.current = next; setQueued(next); };
  /** Drops what the run has already read. */
  const settleQueue = (messages: Parameters<typeof stillQueued>[1]) => {
    const left = stillQueued(queue.current, messages);
    if (left.length < queue.current.length) setQueue(left);
  };
  const removeQueued = (index: number) => {
    const task = queue.current[index];
    setQueue(queue.current.filter((_, at) => at !== index));
    if (active && watch && task) void api.unsteer(active.id, watch.run, task.id).catch(() => undefined);
  };
  /** Puts `first` and everything queued back in the composer, ahead of what is typed there. */
  const unsend = (first: string[] = [], firstImages: string[] = []) => {
    const unsent = [...first, ...queue.current.map(task => task.text)];
    const pictures = [...firstImages, ...queue.current.flatMap(task => task.images ?? [])];
    if (pictures.length) setImages(current => [...pictures, ...current]);
    setQueue([]);
    if (unsent.length) setText((current) => [...unsent, current].filter(Boolean).join('\n\n'));
  };

  /** Switch only after loading succeeds. A newly created session keeps its own live input. */
  function switchInput(next: AgentSessionDetail | null, run?: string, deleted = false) {
    if (!deleted) taskDrafts.save(activeId.current, typed.current, queue.current, watchRef.current?.run, attached.current);
    const saved = taskDrafts.take(next?.session.id ?? null, next?.messages.map(record => record.payload), run);
    setQueue(saved.queued);
    setText(saved.text);
    setImages(saved.images ?? []);
  }

  /** Reconcile a start with fresh host data. Never submit work from a status check. */
  function checkStart(detail: AgentSessionDetail, runs: readonly { id: string; status: string; error?: string | null }[]) {
    const { id } = detail.session;
    if (!taskDrafts.needsCheck(id)) return false;
    const checked = taskDrafts.checkStart(id, detail.messages.map(message => message.payload), runs);
    if (!checked) return false;
    cutShort.current.delete(id);
    if (!checked.accepted) {
      const pictures = checked.images;
      if (pictures?.length) setImages(current => [...pictures, ...current]);
      setText(current => [checked.text, current].filter(Boolean).join('\n\n'));
      setError('The host has no record of that task. Your message is back in the draft.');
    } else {
      const last = runs[0];
      setError(last?.status === 'failed' && last.error ? agentErrorText(last.error) : '');
    }
    return true;
  }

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
    const [available, stored, tools, limits, loaded] = await Promise.all([
      host.models(), api.sessions(), api.tools(), api.capabilities(), host.loadedModel().catch(() => null),
    ]);
    setModels(available);
    setSessions(stored);
    setCatalog(tools);
    setCapabilities(limits);
    // A new task edits its folder directly. Never silently reuse another task's
    // isolated checkout or switch from that checkout to its source repository.
    setDraft((current) => ({
      ...current, model: current.model || [chatModel, loaded, stored[0]?.model].find(
        candidate => available.some(({ id }) => id === candidate)) || '',
      workspace: current.workspace || (limits.workspace_listing || stored[0]?.runtime_metadata?.worktree ? '' : stored[0]?.workspace_path || ''),
    }));
  });

  useEffect(() => { void refresh(); }, []);

  async function refreshModels(manual = false) {
    const request = ++modelRequest.current;
    const current = () => mounted.current && modelRequest.current === request;
    setReadingModels(true);
    setModelError('');
    try {
      const available = await host.models(manual && !!onOpenHostModels);
      if (!current()) return;
      setModels(available);
      setDraft(value => available.some(entry => entry.id === value.model) ? value : { ...value, model: '' });
    } catch (cause) {
      if (!current()) return;
      if (refused(cause)) onUnauthorized(cause);
      else setModelError(errorText(cause));
    } finally {
      if (current()) setReadingModels(false);
    }
  }

  const seenRevision = useRef(modelsRevision);
  useEffect(() => {
    if (visible && !busy && seenRevision.current !== modelsRevision) {
      seenRevision.current = modelsRevision;
      void refreshModels();
    }
  }, [modelsRevision, visible, busy]);

  const lastChatModel = useRef(chatModel);
  useEffect(() => {
    if (chatModel === lastChatModel.current || !models.some(({ id }) => id === chatModel)) return;
    lastChatModel.current = chatModel;
    setDraft(current => ({ ...current, model: chatModel }));
  }, [chatModel, models]);

  const openedRequest = useRef<number | null>(null);
  useEffect(() => {
    if (!requestedSession?.id || navLocked || requestedSession.nonce === openedRequest.current) return;
    requestedSession.consume();
    openedRequest.current = requestedSession.nonce;
    void openSession(requestedSession.id);
  }, [requestedSession, navLocked]);

  function newTask() {
    setLive(null);
    switchInput(null);
    cancelResync();
    setWatch(null);
    closeDrawer();
    setShowTeam(false);
    setSelectedChildId(null);
    select(null);
    setView(emptyView);
    setError('');
  }

  async function openSession(id: string) {
    setLive(null);
    cancelResync();
    closeDrawer();
    setShowTeam(false);
    setSelectedChildId(null);
    await attempt('Loading task…', async () => {
      const { detail, runningElsewhere: elsewhere, interrupted, runs, liveRun } = await api.openSession(
        id, () => controller.isRunning(id));
      // Only detach the previous session's watch and queue once the target session actually loaded.
      if (!mounted.current) return;
      switchInput(detail, liveRun?.id);
      const checked = checkStart(detail, runs);
      setWatch(null);
      followBottom();
      if (interrupted) cutShort.current.add(id);
      setSessions((current) => current.some(entry => entry.id === id)
        ? current.map((entry) => entry.id === id ? detail.session : entry)
        : [detail.session, ...current]);
      select(detail.session, elsewhere && !liveRun);
      setView(viewFromDetail(detail));
      if (!checked && !elsewhere && detail.session.last_run_status === 'failed') {
        const latest = runs[0];
        if (latest?.status === 'failed' && latest.error) setError(agentErrorText(latest.error));
      }
      if (liveRun) {
        followRun(id, liveRun.id);
      } else if (elsewhere) {
        const latest = await api.session(id);
        select(latest.session);
        setView(viewFromDetail(latest));
      }
    });
  }

  async function compactTask() {
    if (!active || locked || runningElsewhere || needsCheck) return;
    const { id } = active;
    cancelResync();
    await attempt('Compacting context…', async () => {
      const run = await api.compact(id);
      if (mounted.current && activeId.current === id) followRun(id, run.id);
    });
  }

  async function applyWorktree(revision: WorktreeReview['revision']) {
    if (!active || !mounted.current || active.id !== activeId.current || settled) return;
    cancelResync();
    const id = active.id;
    setBusy('Applying changes…');
    setError('');
    try {
      const applied = await api.applyWorktree(id, revision);
      if (!mounted.current || activeId.current !== id) return;
      replace(applied.session);
      setSheet(null);
      const count = applied.changed_paths.length;
      Alert.alert(applied.already_up_to_date ? 'Already up to date' : 'Changes applied',
        count + (count === 1 ? ' file in ' : ' files in ') + revision.worktree.source_path + ' on ' + hostName);
    } finally {
      if (mounted.current) setBusy('');
    }
  }

  async function forkTask() {
    if (!active) return;
    const { id } = active;
    const copies: AgentSessionSummary[] = [];
    await attempt('Forking task…', async () => { copies.push(await api.fork(id)); });
    if (copies[0]) await openSession(copies[0].id);
  }

  async function changeFiles(step: 'undo' | 'redo') {
    if (!active) return;
    const { id } = active;
    await attempt(step === 'undo' ? 'Undoing changes…' : 'Restoring changes…', async () => {
      // Shown before the reload, so a failed reload can't leave a button that undoes one more turn.
      replace((await api.changeFiles(id, step)).session);
      const detail = await api.session(id);
      if (activeId.current !== id) return;
      replace(detail.session);
      setView(viewFromDetail(detail));
      followBottom();
    });
  }

  function changedTask(id: string, title: string | null) {
    // A pending drawer or foreground read may still contain the old task.
    cancelDrawerRead();
    listRevision.current++;
    setMenu(null);
    if (title !== null) {
      setSessions(current => current.map(entry => entry.id === id ? { ...entry, title } : entry));
      if (activeId.current === id) {
        if (!view.running) cancelResync();
        setActive(current => current?.id === id ? { ...current, title } : current);
      }
      return;
    }
    taskDrafts.remove(id);
    setSessions(current => current.filter(entry => entry.id !== id));
    if (activeId.current === id) {
      switchInput(null, undefined, true);
      cancelResync();
      setWatch(null);
      select(null);
      setView(emptyView);
    }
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
    if (busy || worktree) return;
    if (!active) {
      setDraft((current) => ({ ...current, workspace: wanted, worktree: !!wanted && isolateFolder }));
      return setSheet(null);
    }
    if (!wanted) return;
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
    void setTools(editTools(enabled, editableTools, { toggle: name }));
  };

  const toggleTarget = (target: string) => {
    const next = targets.includes(target) ? targets.filter(name => name !== target) : [...targets, target];
    if (!next.length) return;
    if (!active) return setDraft(current => ({ ...current, targets: next }));
    void attempt('Changing screens…', async () => {
      const updated = await api.patchSession(active.id, { computer_use_targets: next });
      replace(updated);
    });
  };

  const needsCheck = !!active && taskDrafts.needsCheck(active.id);
  const stopping = !!(watch?.stopping || starting.current?.stopping);
  const canSubmit = !busy && !attaching && !runningElsewhere && !deciding && !needsCheck && !stopping;
  const hasMessage = !!text.trim() || (!view.question && images.length > 0);
  const imageInputs = models.find(entry => entry.id === model)?.capabilities?.input_modalities;
  const textOnly = !!imageInputs?.length && !imageInputs.includes('image');

  async function attachImages() {
    if (attaching || images.length >= maxTaskImages) return;
    if (textOnly) return setError('Choose a model with image input to attach photos.');
    setAttaching(true);
    setError('');
    const id = activeId.current;
    try {
      const files = await pickLibraryMedia(true, maxTaskImages - images.length);
      const urls: string[] = [];
      try {
        for (const file of files) {
          const base64 = await file.read();
          // The library can report the original HEIC format after exporting JPEG data.
          const mimeType = base64.startsWith('/9j/') ? 'image/jpeg'
            : base64.startsWith('iVBOR') ? 'image/png' : file.mimeType;
          const problem = photoProblem({ base64, mimeType });
          if (problem) throw new Error(problem);
          urls.push('data:' + mimeType + ';base64,' + base64);
        }
      } finally {
        for (const file of files) file.discard?.();
      }
      if (!mounted.current || activeId.current !== id || !urls.length) return;
      const next = [...attached.current, ...urls];
      const problem = taskImageProblem(typed.current, next);
      if (problem) return setError(problem);
      setImages(next);
    } catch (cause) {
      if (mounted.current && activeId.current === id) setError(errorText(cause));
    } finally {
      if (mounted.current) setAttaching(false);
    }
  }

  function submit() {
    if (!canSubmit || !hasMessage) return;
    const prompt = text.trim();
    if (!model) return setError('Choose a model before starting a task.');
    if (active && view.question) { setText(''); return void answer(prompt); }
    const problem = images.length && (textOnly ? 'Choose a model with image input or remove the photos.' : taskImageProblem(prompt, images));
    if (problem) return setError(problem);
    setText('');
    setImages([]);
    if (locked) {
      const task = queuedTask(prompt, images);
      setQueue([...queue.current, task]);
      // A refusal needs no handling: the task stays queued and is sent when the run ends.
      if (active && watch && !watch.stopping) void api.steer(active.id, watch.run, task).catch(() => undefined);
      return;
    }
    Keyboard.dismiss();
    void send(prompt, undefined, images);
  }

  // Failures and external stops return queued work to the composer.
  useEffect(() => {
    if (locked || runningElsewhere || !queued.length) return;
    if (view.error || error || needsCheck) return unsend();
    setQueue(queued.slice(1));
    void send(queued[0].text, queued[0].id, queued[0].images);
  }, [locked, runningElsewhere, queued]);

  async function answer(reply: string) {
    const question = view.question;
    if (!active || !question || deciding) return;
    setDeciding(true);
    try {
      await api.answer(active.id, question.runId, question.questionId, reply);
      setView((current) => ({ ...current, question: null }));
    } catch (cause) {
      setText(current => [reply, current].filter(Boolean).join('\n\n'));
      report(cause);
    } finally {
      setDeciding(false);
    }
  }

  async function send(prompt: string, runId?: string, pictures: string[] = []) {
    cancelResync();
    followBottom();
    let session = active;
    if (!session) {
      const created = await attempt('Starting task…', async () => {
        session = await api.createSession({
          title: Array.from(prompt).slice(0, 60).join('') || 'Image task', workspace_path: workspace || null, model, permission_mode: mode,
          ...(draft.runtime ? { runtime_id: draft.runtime } : {}),
          ...(draft.tools ? { enabled_tools: draft.tools } : {}),
          ...(draft.targets ? { computer_use_targets: draft.targets } : {}),
          ...(draft.worktree && workspace ? { confine_to_worktree: true } : {}),
        });
        if (draft.worktree && !session.runtime_metadata?.worktree) {
          throw new DaemonError('The host did not create an isolated worktree. No task was sent.');
        }
        cancelDrawerRead();
        listRevision.current++;
        select(session);
        setSessions((current) => [session!, ...current.filter(entry => entry.id !== session!.id)]);
      });
      if (!created || !session) return unsend([prompt], pictures);
    }
    const id = session.id;
    const task = runId ? { id: runId, text: prompt, images: pictures } : queuedTask(prompt, pictures);
    const optimistic = { role: 'user' as const, text: prompt, images: pictures, timestamp: new Date().toISOString() };
    setError('');
    setView((current) => ({
      ...current, running: true, summary: null, error: '',
      messages: [...current.messages, optimistic],
    }));
    cutShort.current.delete(id);
    const start = { session: id, stopping: false };
    starting.current = start;
    let legacy = false;
    try {
      try {
        const run = await api.start(id, prompt, task.id, pictures);
        if (mounted.current && activeId.current === id) followRun(id, run.id, start.stopping);
        if (start.stopping) void stopHosted(id, run.id);
        return;
      } catch (cause) {
        // Only hosts without the runs endpoint need the phone's legacy loop.
        const unsupported = cause instanceof DaemonError && (cause.status === 404 || cause.status === 405);
        if (start.stopping) {
          if (unsupported) {
            // Nothing has started. Do not launch the legacy loop after Stop.
            if (mounted.current && activeId.current === id) {
              unsend([prompt], pictures);
              setView(current => ({ ...current, running: false, progress: '', messages: current.messages.filter(item => item !== optimistic) }));
            }
            return;
          }
          // A lost response can still mean the host started this exact run.
          if (cause instanceof UnreachableError) {
            const stopped = await api.stop(id, task.id).catch(() => null);
            if (stopped) {
              if (mounted.current && activeId.current === id) followRun(id, stopped.id, true);
              return;
            }
          }
        }
        if (!unsupported) throw cause;
        starting.current = null;
        legacy = true;
        await controller.run(id, prompt, pictures);
      }
    } catch (cause) {
      if (!mounted.current) return;
      cancelResync();
      const refused = cause instanceof DaemonError && [400, 401, 403, 413, 422].includes(cause.status ?? 0);
      if (activeId.current === id && refused) {
        unsend([prompt], pictures);
        setView(current => ({ ...current, running: false, progress: '', messages: current.messages.filter(item => item !== optimistic) }));
      } else {
        taskDrafts.unconfirmed(id, task, view.messages);
        cutShort.current.add(id);
        if (activeId.current === id) setView(current => ({ ...current, running: false, progress: '' }));
      }
      if (activeId.current === id) report(cause);
    } finally {
      if (starting.current === start) starting.current = null;
      if (legacy && mounted.current) void api.session(id).then(({ session: stored }) => {
        if (!mounted.current) return;
        setSessions((current) => current.map((entry) => entry.id === id ? stored : entry));
        if (activeId.current === id) setActive(stored);
      }).catch(() => undefined);
    }
  }

  /** Check delivery first. Only a separate Continue request can resume work. */
  async function resume() {
    if (!active) return;
    cancelResync();
    const id = active.id;
    let prompt = CONTINUE_PROMPT;
    let pictures: string[] = [];
    const read = await attempt('Loading task…', async () => {
      const { detail, runs, liveRun } = await api.snapshot(id);
      if (!mounted.current || activeId.current !== id) { prompt = ''; return; }
      replace(detail.session);
      if (checkStart(detail, runs) || liveRun || runIsActive(detail.session.last_run_status)) {
        prompt = '';
        setView(viewFromDetail(detail));
        if (liveRun) followRun(id, liveRun.id);
        else setRunningElsewhere(runIsActive(detail.session.last_run_status));
        return;
      }
      const existing = runs.find(run => run.status === 'interrupted');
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
        await api.resume(id, existing.id);
        prompt = '';
        setView(viewFromDetail(detail));
        followRun(id, existing.id);
        return;
      }
      const asked = unsentPrompt(view.messages, viewFromDetail(detail).messages);
      if (asked === null) return;
      prompt = asked;
      pictures = view.messages.findLast(message => message.role === 'user')?.images ?? [];
      // The loaded session may hold the task though the host does not: load it afresh so it is not sent twice over.
      await controller.close(id).catch(() => undefined);
      if (activeId.current === id) setView(viewFromDetail(detail));
    });
    if (read && (prompt || pictures.length) && activeId.current === id) void send(prompt, undefined, pictures);
  }

  async function stopHosted(id: string, run: string) {
    try {
      await api.stop(id, run);
    } catch (cause) {
      if (!mounted.current || activeId.current !== id || watchRef.current?.run !== run) return;
      setWatch(current => current?.run === run ? { ...current, stopping: false } : current);
      unsend();
      report(cause);
    }
  }

  async function stop(interrupt = false, index?: number) {
    if (!active || stopping) return;
    if (interrupt) {
      const typed = text.trim();
      if (index === undefined && images.length) {
        const problem = textOnly ? 'Choose a model with image input or remove the photos.' : taskImageProblem(typed, images);
        if (problem) return setError(problem);
      }
      const prompt = index === undefined ? hasMessage && queuedTask(typed, images) : queue.current[index];
      if (!watch || !prompt) return;
      setError('');
      setQueue([prompt, ...queue.current.filter((_, at) => at !== index)]);
      if (index === undefined) { setText(''); setImages([]); }
      Keyboard.dismiss();
    } else unsend();
    if (starting.current?.session === active.id) {
      // The host can assign a different ID, e.g. when it already consumed a steer.
      starting.current.stopping = true;
      setView(current => ({ ...current, progress: 'Stopping task…' }));
    } else if (watch) {
      // Keep the queue locked until the stream confirms a terminal status.
      setWatch(current => current?.session === watch.session && current.run === watch.run
        ? { ...current, stopping: true } : current);
      await stopHosted(active.id, watch.run);
    } else {
      try { await controller.cancel(active.id); } catch (cause) { report(cause); }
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
  const modes = permissionModesFor(capabilities);
  const folders = useMemo(() => {
    if (!listingFolders) return [...new Set(sessions.map(taskFolder).filter(Boolean))];
    const search = folder.trim().toLowerCase();
    return (sharedFolders ?? []).filter(path => path.toLowerCase().includes(search));
  }, [sessions, listingFolders, sharedFolders, folder]);
  const childApproval = watch && view.delegations.some(child => child.parentRunId === watch.run &&
    (child.status === 'awaiting-approval' || child.approvalId || child.approvals?.length));
  const activeStatus = view.running ? (view.approvals.length || childApproval ? 'Needs approval' : view.question ? 'Needs input' : 'Running')
    : runningElsewhere ? 'Running elsewhere' : view.summary ? 'Completed' : '';
  const taskStatus = useCallback((session: AgentSessionSummary) => {
    if (taskDrafts.needsCheck(session.id)) return 'Check delivery';
    if (session.id === active?.id && activeStatus) return activeStatus;
    return cutShort.current.has(session.id) ? 'Interrupted' : runStatusLabel(session.last_run_status);
  }, [active?.id, activeStatus, taskDrafts]);
  const listed = useMemo(() => filterTasks(sessions, taskQuery, taskStatus), [sessions, taskQuery, taskStatus]);
  const needsInput = !busy && !stopping && !deciding && (view.approvals.length > 0 || !!view.question);
  const status = busy || (stopping && 'Stopping task…') || (deciding && 'Sending decision…')
    || (childApproval && 'A subagent needs approval…') || view.progress
    || (runningElsewhere ? 'Running elsewhere. Reopen this task to refresh.' : view.running ? 'Working…' : '');
  const blank = !needsCheck && !view.delegations.length && rows.length === 0 && !view.running && !queued.length;
  const activeModel = useMemo(() => models.find(entry => entry.id === model), [model, models]);
  const remote = isRemoteModel(activeModel ?? { id: model });
  const modelLabel = (remote ? 'Remote · ' : '') + friendlyName(model, activeModel?.name);
  const runtimes = (['light', 'heavy'] as const).flatMap((id) => {
    const match = capabilities?.runtimes?.find(r => r.available && (id === 'light' ? r.id === 'light' || r.id === 'simple' : r.id === 'heavy' || r.id === 'powerful'));
    return match ? [{ id: match.id as NonNullable<Draft['runtime']>, label: id === 'light' ? 'Light' : 'Heavy' }] : [];
  });
  const settled = locked || runningElsewhere || needsCheck;
  // Dictation, stop and steer can all be present. Keep the permission mode
  // readable first, then use extra space for the project name and tool count.
  const room = toolsWidth / Math.max(1, Math.min(fontScale, barTextScale));
  const compactMode = { ask: 'Ask', 'approve-for-me': 'Review', 'sandbox-only': 'Sandbox', 'skip-permissions': 'Skip' };
  const modeLabel = room >= (mode === 'ask' ? 228 : 295) ? PERMISSION_LABELS[mode].title
    : room >= 200 ? compactMode[mode] : '';
  const isolated = worktree || (!active && draft.worktree);
  const folderLabel = room < (mode === 'ask' ? 275 : 290) ? '' : isolated ? 'Isolated'
    : workspace ? Array.from(folderName(workspace)).length > 9 && room < 345 ? 'Project' : folderName(workspace) : 'Folder';
  const chip = (label: string, hint: string, target: NonNullable<typeof sheet>) =>
    <Pressable accessibilityRole="button" accessibilityLabel={hint} accessibilityState={{ disabled: settled }} disabled={settled} hitSlop={4}
      style={({ pressed }) => [styles.chip, {
        maxWidth: target === 'workspace' ? Math.max(38, toolsWidth - (mode === 'ask' ? 193 : 242)) : 170,
        minWidth: 38, minHeight: 38, paddingHorizontal: 7, gap: 4, justifyContent: 'center',
      }, pressed && { opacity: 0.6 }, settled && styles.disabled]}
      onPress={() => { setFolder(listingFolders ? '' : workspace); setIsolateFolder(!!draft.worktree); setSheet(target); }}>
      <Glyph icon={{ workspace: Folder, tools: Wrench, mode: ShieldCheck, models: Bot }[target]} size={15} />
      {label ? <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{label}</Text> : null}
    </Pressable>;
  const openDrawer = () => {
    Keyboard.dismiss();
    setShowDrawer(true);
    setListError('');
    cancelDrawerRead();
    if (busy === 'Refreshing…') return;
    const request = new AbortController();
    drawerRead.current = request;
    const revision = ++listRevision.current;
    const current = () => mounted.current && !request.signal.aborted && listRevision.current === revision;
    setListLoading(true);
    void api.sessions(request.signal).then(stored => {
      if (current()) setSessions(stored);
    }, cause => {
      if (!current()) return;
      if (refused(cause)) onUnauthorized(cause);
      setListError(agentErrorText(errorText(cause)));
    }).finally(() => {
      if (mounted.current && drawerRead.current === request) {
        drawerRead.current = null;
        setListLoading(false);
      }
    });
  };

  return <KeyboardScreen onEdgeSwipe={openDrawer}>
    <Header left={<IconButton filled icon={Menu} label="Menu" onPress={openDrawer} />} title={active?.title ?? 'New task'}
      subtitle={modelLabel || 'Choose model'} titleLabel={`Choose model. ${modelLabel || 'None chosen'}`} titleDisabled={settled}
      onTitle={() => setSheet('models')}
      right={<View style={styles.inline}>
        <IconButton filled icon={Monitor} size={19} label={'Live View on ' + hostName} onPress={() => openLive()} />
        <IconButton filled icon={SquarePen} size={19} label="New task" disabled={navLocked} onPress={newTask} />
      </View>} />
    {visible && live ? <LiveView initialScreen={live.link} key={active?.id || 'new'} api={api} task={active?.id} hostName={hostName}
      supported={supported} onClose={() => setLive(null)} onUnauthorized={onUnauthorized} /> : null}
    {remote ? <Text accessibilityLiveRegion="polite" style={[styles.listMeta, { textAlign: 'center', marginHorizontal: 16, marginBottom: 6 }]}>
      Tasks and tool results go to the remote model server.
    </Text> : null}
    {active && view.delegations.length ? <Pressable accessibilityRole="button" onPress={() => setShowTeam(true)} style={styles.strip}>
      <Glyph icon={Users} size={15} color={childApproval ? palette.accent : undefined} />
      <Text style={[styles.listMeta, styles.flex, { color: palette.soft }]}>{view.delegations.length} {view.delegations.length === 1 ? 'subagent' : 'subagents'}</Text>
      {childApproval ? <Badge label="Needs approval" tone="accent" /> : null}
      <Glyph icon={ChevronRight} size={15} color={palette.muted} />
    </Pressable> : null}
    {error || view.error ? <ErrorText message={error || view.error || ''} style={{ marginHorizontal: 16, marginVertical: 6 }} /> : null}
    {blank ? <EmptyState icon={Bot} title="What should I work on?">
      <Text style={styles.emptyText}>{!model ? 'Choose a model to start.' : !workspace
        ? `Describe a task on ${hostName}. Choose a folder to work with files or run commands.`
        : `Describe a task. It runs on ${hostName}, in ${folderName(workspace)}.`}</Text>
      {!model && !busy ? <View style={{ marginTop: 6 }}>
        {error && !models.length ? <Action label="Retry" onPress={() => void refresh()} />
          : !models.length && onOpenHostModels ? <Action label="Add a model" onPress={onOpenHostModels} />
          : <Action label="Choose model" onPress={() => setSheet('models')} />}
      </View> : null}
      {model && !workspace && !busy ? <View style={{ marginTop: 6 }}><Action icon={Folder} label="Choose folder" onPress={() => { setFolder(''); setSheet('workspace'); }} /></View> : null}
    </EmptyState> : <View style={styles.flex}>
      <Transcript style={styles.flex} contentContainerStyle={styles.messages} scroll={transcript}
        keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
        <TaskTranscript key={active?.id} rows={rows} openLive={openLive} />
        <Reasoning live text={view.reasoning} />
        {view.streaming ? <View style={styles.assistant}><Markdown text={view.streaming} /></View> : null}
        {view.summary && !view.running ? <RunReport summary={view.summary} /> : null}
        {unfinished ? <View style={{ gap: 6, alignItems: 'flex-start' }}>
          <Text style={styles.listMeta}>{needsCheck ? 'Check whether the host received your message before sending more.'
            : view.error ? 'This task stopped before it finished.' : 'This task was interrupted before it finished.'}</Text>
          <Action small icon={needsCheck ? RotateCw : Play} label={needsCheck ? 'Check delivery' : 'Continue'}
            quiet onPress={() => void resume()} />
        </View> : null}
        {active && rows.length && !settled ? <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 8 }}>
          {active.runtime_metadata?.undo?.length ?
            <Action small icon={Undo2} label="Undo changes" quiet onPress={() => void changeFiles('undo')} /> : null}
          {active.runtime_metadata?.redo?.length ?
            <Action small icon={Redo2} label="Redo" quiet onPress={() => void changeFiles('redo')} /> : null}
          <Action small icon={GitFork} label="Fork task" quiet onPress={() => void forkTask()} />
          {capabilities?.manual_compaction && !unfinished ?
            <Action small label="Compact context" quiet onPress={() => void compactTask()} /> : null}
        </View> : null}
        <Queued messages={queued.map(task => task.images?.length ? [task.text, task.images.length + ' image(s)'].filter(Boolean).join(' · ') : task.text)} onSendNow={watch && !watch.stopping ? index => void stop(true, index) : undefined} onRemove={removeQueued} />
        {view.approvals.length || view.question ? <View style={{ gap: 12 }}
          onLayout={({ nativeEvent: { layout } }) => { requestTop.current = Math.max(0, layout.y - 12); }}>
          {view.approvals.map((approval) =>
            <ApprovalCard key={approval.id} approval={approval} busy={deciding}
              reviewNote={view.timeline.findLast(entry =>
                (entry.approvalId === approval.id || (!entry.approvalId && entry.tool === approval.tool))
                && (entry.status === 'reviewing' || entry.status === 'awaiting-approval'))?.reviewNote}
              onDecide={(...args) => void decide(...args)} />)}
          {view.question ? <View style={styles.assistant}>
            <Text selectable style={styles.body}>{view.question.question}</Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 8, marginTop: 8 }}>
              {view.question.options.map(option =>
                <Action key={option} small label={option} disabled={deciding} onPress={() => void answer(option)} />)}
            </View>
            <Text style={styles.listMeta}>{view.question.options.length ? 'Or type your own answer below.' : 'Type your answer below.'}</Text>
          </View> : null}
        </View> : null}
      </Transcript>
      {atBottom || needsInput ? null : <JumpToLatest onPress={jump} />}
    </View>}
    {canSubmit && watch && view.running && !view.question && hasMessage && !watch.stopping ?
      <View style={{ flexDirection: 'row', justifyContent: 'center', paddingVertical: 4 }}><Action small label="Interrupt and send" quiet onPress={() => void stop(true)} /></View> : null}
    {needsInput ? <Pressable accessibilityRole="button" accessibilityLiveRegion="polite"
      accessibilityHint="Scroll to the pending request" hitSlop={4} style={({ pressed }) => [styles.status,
        { minHeight: 40 }, pressed && { opacity: 0.6 }]} onPress={() => {
        Keyboard.dismiss();
        transcript.props.ref.current?.scrollTo({ y: requestTop.current, animated: true });
      }}>
      <Glyph icon={ShieldQuestion} size={18} color={palette.accent} />
      <Text style={[styles.statusText, { color: palette.accent, fontWeight: '600' }]}>
        {view.approvals.length ? 'Review approval request' : 'View question'}
      </Text>
    </Pressable> : status ? <Busy inline label={status} /> : null}
    {images.length ? <View style={{ marginHorizontal: 16 }}><TaskImages images={images}
      remove={index => setImages(current => current.filter((_, i) => i !== index))} /></View> : null}
    <Composer onToolsWidth={setToolsWidth} input={<TextInput accessibilityLabel="Task" placeholder={view.question ? 'Your answer' : active ? 'Give it more to do' : 'Describe a task'}
      style={styles.composeInput} value={text} editable={busy !== 'Loading task…'} onChangeText={setText} multiline />}
      tools={<>
        {!view.question ? <IconButton icon={Images} size={18} label="Attach photos"
          disabled={!canSubmit || images.length >= maxTaskImages} onPress={() => void attachImages()} /> : null}
        {chip(folderLabel, isolated ? `Git worktree, ${workspace}` : workspace ? `Folder, ${workspace}` : 'Choose folder', 'workspace')}
        {chip(modeLabel, `Permissions, ${PERMISSION_LABELS[mode].title}`, 'mode')}
        {chip(room >= 225 ? `${enabledCount}` : '', `Tools, ${enabledCount} of ${offered.length} on`, 'tools')}
      </>}
      actions={<>
        {voiceHost ? <VoiceButton host={voiceHost} mode="dictate" insert={words => setText(old => [old, words].filter(Boolean).join(' '))} /> : null}
        {view.running && !busy && !stopping ? <StopButton onPress={() => void stop()} /> : null}
        {!view.running || hasMessage ? <SendButton label={view.question ? 'Answer' : locked ? 'Steer task' : 'Send'} disabled={!canSubmit || !hasMessage} onPress={submit} /> : null}
      </>} />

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
          <ScrollView contentContainerStyle={styles.sheetBody}>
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

    <Sheet title="Agent model" visible={sheet === 'models'} onClose={() => setSheet(null)}
      onDismiss={() => {
        if (openingLibrary.current) { openingLibrary.current = false; onOpenHostModels?.(); }
      }}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        {modelError ? <ErrorText message={modelError} /> : null}
        {!models.length && !readingModels && !modelError ? <Text style={[styles.emptyText, { paddingVertical: 12 }]}>
          {onOpenHostModels ? `No chat models on ${hostName} yet.` : 'Ask the host administrator to add a chat model, then refresh.'}
        </Text> : null}
        <Group>{models.map(entry => <Row key={entry.id} title={friendlyName(entry.id, entry.name)} detail={chatModelDetail(entry)}
          checked={entry.id === model} onPress={() => void chooseModel(entry.id)} />)}</Group>
        <Group>
          {onOpenHostModels ? <Row title="Add or manage models" onPress={() => {
            setSheet(null);
            if (Platform.OS === 'ios') openingLibrary.current = true;
            else onOpenHostModels();
          }} /> : null}
          <Row icon={RotateCw} title={readingModels ? 'Refreshing…' : 'Refresh list'} trailing={<View />}
            disabled={!!busy || readingModels} onPress={() => void refreshModels(true)} />
        </Group>
      </ScrollView>
    </Sheet>

    <Sheet title={worktree ? 'Isolated Git worktree' : 'Folder on the host'} visible={sheet === 'workspace'} onClose={() => setSheet(null)}>
      {active && worktree ? <WorktreePanel key={active.id} task={active} api={api} hostName={hostName}
        visible={visible && sheet === 'workspace'} canReview={!!capabilities?.worktree_review}
        locked={settled} unfinished={unfinished} busy={busy} apply={applyWorktree} onUnauthorized={onUnauthorized} />
        : <FlatList data={folders} keyExtractor={path => path} keyboardShouldPersistTaps="handled"
        keyboardDismissMode={dragDismiss} contentContainerStyle={{ paddingHorizontal: 16, paddingBottom: 4 }}
        ListHeaderComponent={<View style={{ gap: 12, paddingBottom: 6 }}>
          <Text style={styles.listMeta}>Choose a project on {hostName}. The agent can edit files and run commands there.</Text>
          {!active && capabilities?.worktree_confinement ? <Group>
            <Row title="Use a separate Git worktree" detail="Keep changes in a new checkout. Requires a Git repository."
              disabled={!!busy} onPress={() => setIsolateFolder(!isolateFolder)}
              trailing={<View pointerEvents="none"><SettingSwitch accessible={false} value={isolateFolder} /></View>} />
          </Group> : null}
          {listingFolders ? <>
            <View style={styles.inline}>
              <Text accessibilityRole="header" style={[styles.listText, styles.flex]}>Available folders</Text>
              <IconButton icon={RotateCw} label="Refresh folders" disabled={!!busy || (!sharedFolders && !folderError)}
                onPress={() => setReloadFolders(n => n + 1)} />
            </View>
            {folderError ? <ErrorText message={folderError} /> : !sharedFolders ? <Busy inline label="Checking folders…" />
              : !sharedFolders.length ? <Text style={styles.listMeta}>
                Ask the host owner to share a folder in Manage → Users &amp; Devices. For the owner’s own account, open a folder in Agent on the host.
              </Text> : null}
            {sharedFolders && (sharedFolders.length > 5 || folder) ? <TextInput accessibilityLabel="Find a folder"
              placeholder="Find a folder" autoCapitalize="none" autoCorrect={false} style={styles.input}
              value={folder} onChangeText={setFolder} /> : null}
            {sharedFolders?.length && !folders.length ? <Text style={styles.listMeta}>No matching folders.</Text> : null}
          </> : <TextInput accessibilityLabel="Folder path" placeholder="/Users/you/project"
            autoCapitalize="none" autoCorrect={false} style={[styles.input, { fontSize: 15 }]} editable={!busy}
            value={folder} onChangeText={setFolder} onSubmitEditing={() => { if (folder.trim()) void chooseWorkspace(folder); }} />}
          {error ? <ErrorText message={error} /> : null}
          {!listingFolders ? <Action label={busy || 'Use this folder'} disabled={!folder.trim() || !!busy} onPress={() => void chooseWorkspace(folder)} /> : null}
          {!active && workspace ? <Action label="Use no folder" quiet disabled={!!busy} onPress={() => void chooseWorkspace('')} /> : null}
          {!listingFolders && folders.length ? <Text accessibilityRole="header" style={styles.section}>Used before</Text> : null}
        </View>}
        renderItem={({ item: path }) => <Row icon={Folder} title={folderName(path)} detail={path} checked={path === workspace}
          disabled={!!busy} onPress={() => void chooseWorkspace(path)} />} />}
    </Sheet>

    <Sheet title="Permissions" visible={sheet === 'mode'} onClose={() => setSheet(null)}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        <Group footer="Skipping permissions and unprompted host actions can only be turned on from the host itself.">
          {modes.map((option) => <Row key={option} title={PERMISSION_LABELS[option].title} detail={PERMISSION_LABELS[option].detail}
            checked={option === mode} onPress={() => void chooseMode(option)} />)}
        </Group>
      </ScrollView>
    </Sheet>

    <Sheet title="Tools" visible={sheet === 'tools'} onClose={() => setSheet(null)}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        {!active && runtimes.length > 1 ? <Segmented label="Runtime" disabled={!!busy} options={runtimes.map(({ id, label }) => [id, label] as const)}
          value={runtimes.find(({ id, label }) => id === runtime || label.toLowerCase() === runtime)?.id ?? runtimes[0]!.id}
          onChange={(id) => setDraft(current => ({ ...current, runtime: id,
            tools: current.tools?.filter(name => selectableTools(catalog, null, id, capabilities).some(t => t.name === name)) ?? null }))} /> : null}
        {runtimes.some(({ label }) => label === 'Heavy') ? <Text style={styles.listMeta}>
          {active && (runtime === 'light' || runtime === 'simple') ? 'Start a new Heavy task to use Git and extra host tools.'
            : 'Heavy tasks add Git and host-enabled extra tools.'}</Text> : null}
        <View style={[styles.row, { flexWrap: 'nowrap' }]}>
          <Text style={[styles.listMeta, styles.flex]}>{enabledCount} of {offered.length} on</Text>
          <Action small label="All standard" quiet disabled={!!busy} onPress={() => void setTools(editTools(enabled, editableTools, 'all'))} />
          <Action small label="None" quiet disabled={!!busy} onPress={() => void setTools(editTools(enabled, editableTools, 'none'))} />
          {readingTools ? <ActivityIndicator accessibilityLabel="Checking host tools" style={{ width: 40, height: 40 }} color={palette.muted} />
            : <IconButton label="Refresh host tools" icon={RotateCw} disabled={!!busy} onPress={() => setReloadTools(n => n + 1)} />}
        </View>
        {toolsError ? <ErrorText message={'Could not refresh host tools. ' + toolsError} /> : null}
        {error ? <ErrorText message={error} /> : null}
        {offered.some(tool => tool.name === 'computer_use') ? <Group title="Computer Use"
          footer={sandboxOnly ? 'Choose a permission mode with host access to enable Computer Use.'
            : textOnly ? 'Choose a model with image input so the agent can see screenshots.'
            : isOn('computer_use') && !targets.length ? 'The saved screens are unavailable on this host. Choose a supported screen.'
            : 'Screens run on ' + hostName + '. The model receives screenshots. Choose at least one target when enabled.'}>
          <Row title="Allow screen actions" disabled={!!busy || sandboxOnly || (textOnly && !isOn('computer_use'))}
            trailing={<View pointerEvents="none"><SettingSwitch accessible={false} value={isOn('computer_use')} /></View>}
            onPress={() => toggleTool('computer_use')} />
          {isOn('computer_use') ? screenTargets.map(target =>
            <Row key={target} title={screenNames[target]} disabled={!!busy || (targets.length === 1 && targets.includes(target))}
              trailing={<View pointerEvents="none"><SettingSwitch accessible={false} value={targets.includes(target)} /></View>}
              onPress={() => toggleTarget(target)} />) : null}
          {isOn('computer_use') && targets.includes('isolated') ? <Row title="Isolated desktop" detail="Enabled on the host" /> : null}
        </Group> : capabilities?.can_use_computer === false ?
          <Text style={styles.listMeta}>Ask the host owner to enable “Computer use from paired devices” for your account.</Text> : null}
        <Group>{offered.filter(tool => tool.name !== 'computer_use').map((tool) => <Pressable key={tool.name} accessibilityRole="switch" accessibilityLabel={tool.label || tool.name} disabled={!!busy}
          accessibilityState={{ checked: isOn(tool.name), disabled: !!busy }} style={({ pressed }) => [styles.groupRow, pressed && styles.raisedCard]}
          onPress={() => toggleTool(tool.name)}>
          <View style={[styles.flex, { gap: 1 }]}>
            <View style={styles.inline}><Text style={[styles.listText, { flex: 0, flexShrink: 1 }]}>{tool.label || tool.name}</Text><Badge label={tool.risk} /></View>
            {tool.description ? <Text numberOfLines={2} style={styles.listMeta}>{tool.description}</Text> : null}
          </View>
          <View pointerEvents="none"><SettingSwitch accessible={false} value={isOn(tool.name)} /></View>
        </Pressable>)}</Group>
      </ScrollView>
    </Sheet>

    <WorkspaceDrawer open={showDrawer} onClose={closeDrawer} navigation={navigation} current="agent" busy={false}
      title="Tasks" newLabel="New task" newDisabled={navLocked} onNew={newTask}>
      {sessions.length || taskQuery ? <DrawerSearch label="Search tasks" query={taskQuery} onChange={setTaskQuery}
        onSubmit={() => { if (taskQuery.trim() && listed.length === 1 && !navLocked) void openSession(listed[0].id); }} /> : null}
      <FlatList ref={taskList} data={listed} keyExtractor={({ id }) => id} style={styles.flex}
        keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}
        contentContainerStyle={{ paddingHorizontal: 12, paddingTop: 6, paddingBottom: 12 }}
        ListHeaderComponent={busy === 'Refreshing…' || listLoading ? <ActivityIndicator color={palette.accent} />
          : listError ? <View style={{ gap: 6, paddingBottom: 8 }}>
            <ErrorText message={listError} />
            <Action label="Retry" small quiet icon={RotateCw} onPress={openDrawer} />
          </View> : null}
        ListEmptyComponent={!busy && !listLoading && !listError
          ? <Text style={[styles.listMeta, { paddingHorizontal: 12, paddingVertical: 14 }]}>
            {taskQuery.trim() ? 'No matching tasks. Try a title, folder, model or status.' : `Your tasks on ${hostName} will appear here.`}</Text>
          : null}
        renderItem={({ item: session }) => {
          const here = session.id === active?.id;
          const state = taskStatus(session);
          const path = taskFolder(session);
          return <Pressable key={session.id} accessibilityRole="button" accessibilityState={{ selected: here, disabled: navLocked }} disabled={navLocked}
            style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', gap: 10, minHeight: 54, paddingLeft: 12, borderRadius: 13 },
              (here || pressed) && styles.raisedCard, navLocked && styles.disabled]}
            onLongPress={() => setMenu(session)} onPress={() => void openSession(session.id)}>
            <View style={{ width: 8, height: 8, borderRadius: 4, backgroundColor: /^(Running|Needs )/.test(state) ? palette.accent
              : /Failed|Interrupted|Check delivery/.test(state) ? palette.danger : state === 'Completed' ? palette.success : palette.thumb }} />
            <View style={styles.flex}>
              <Text numberOfLines={1} style={[styles.listText, { flex: 0 }, here && { fontWeight: '600' }]}>{session.title}</Text>
              <Text numberOfLines={1} style={styles.listMeta}>{state}  ·  {path ? folderName(path) : 'No folder'}</Text>
            </View>
            <IconButton icon={Ellipsis} size={17} color={palette.muted} label={`Rename or delete ${session.title}`}
              disabled={navLocked} onPress={() => setMenu(session)} />
          </Pressable>;
        }} />
    </WorkspaceDrawer>
    {menu ? <TaskMenu key={menu.id} api={api} task={sessions.find(entry => entry.id === menu.id) ?? menu} hostName={hostName}
      supportsWorktrees={!!capabilities?.worktree_confinement} running={controller.isRunning(menu.id) ||
        (active?.id === menu.id && (view.running || runningElsewhere))}
      onClose={() => setMenu(null)} onUnauthorized={onUnauthorized}
      onRenamed={name => changedTask(menu.id, name)} onDeleted={() => changedTask(menu.id, null)} /> : null}
  </KeyboardScreen>;
}
