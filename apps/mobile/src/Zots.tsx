import { Bell, Check, Menu, Orbit, RefreshCw, X } from 'lucide-react-native';
import { useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { AppState, Keyboard, Pressable, ScrollView, Text, View } from 'react-native';
import {
  DaemonError,
  type AutomationSettings,
  type AutomationsOverview,
  type PersistentAgent,
  type PersistentGoal,
  type ZotMessagePage,
  type ZotToolEvent,
  type ZotTurnWatch,
} from './api.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { createBottomFollower } from './bottomFollower.ts';
import { Markdown } from './Markdown.tsx';
import { withReconnect } from './reconnect.ts';
import { useTheme } from './theme.ts';
import {
  Action, Badge, Busy, Composer, dragDismiss, EmptyState, ErrorText, errorText, Glyph, Header, IconButton, KeyboardScreen, Segmented,
  JumpToLatest, SendButton, Sheet, StopButton, TextInput, useStyles,
} from './ui.tsx';
import { emptyThread, formatCadence, promptWasSaved, updateZotThread } from './zotThreads.ts';
import type { ItemRequest } from './navigation.ts';
import { WorkspaceDrawer, type Navigation } from './WorkspaceDrawer.tsx';

export type ZotClient = {
  automationsOverview(): Promise<AutomationsOverview>;
  zotMessagePage(agentId: string, limit?: number, offset?: number, signal?: AbortSignal): Promise<ZotMessagePage>;
  markZotMessagesRead(agentId: string, through: string): Promise<{ marked_read: number; remaining_unread?: number }>;
  streamZotMessage(
    agentId: string,
    content: string,
    onEvent: (event: import('./api.ts').ZotChatStreamEvent) => void,
    options?: { model?: string | null; signal?: AbortSignal },
  ): Promise<void>;
  zotTurnWatch(agentId: string): ZotTurnWatch;
  zotTurnActive(agentId: string, waitSeconds?: number, signal?: AbortSignal): Promise<boolean>;
  steerGoal(goalId: string, note: string): Promise<PersistentGoal>;
  runGoal(goalId: string): Promise<import('./api.ts').AutomationActivity>;
  updateGoal(
    goalId: string,
    patch: Partial<Pick<PersistentGoal, 'title' | 'instructions' | 'success_criteria' | 'status' | 'cadence_minutes'>>,
  ): Promise<PersistentGoal>;
  updateAutomationSettings(patch: Partial<AutomationSettings>): Promise<AutomationSettings>;
};

function parseTimestamp(input: number | string | null | undefined): Date | null {
  if (typeof input === 'number' && Number.isFinite(input) && input > 0) {
    return new Date(input);
  }
  if (typeof input === 'string' && input.trim()) {
    const raw = input.trim();
    const normalized = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}/.test(raw)
      ? `${raw.replace(' ', 'T')}Z`
      : raw;
    const date = new Date(normalized);
    if (!Number.isNaN(date.getTime())) return date;
  }
  return null;
}

function formatLocalTimestamp(input: number | string | null | undefined): string {
  const date = parseTimestamp(input);
  if (!date) return '';
  const now = new Date();
  const sameDay = date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate();
  try {
    if (sameDay) {
      return date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    }
    return date.toLocaleString([], { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
  } catch {
    return date.toLocaleTimeString();
  }
}

function activeZotsOf(overview: AutomationsOverview | null): PersistentAgent[] {
  if (!overview) return [];
  const active = overview.agents.filter((agent) => agent.status !== 'retired');
  return [...active].sort((a, b) => Number(b.is_primary) - Number(a.is_primary));
}

function ToolChips({ events }: { events: readonly ZotToolEvent[] }) {
  const styles = useStyles();
  const palette = useTheme();
  if (!events.length) return null;
  return <View style={{ gap: 4 }}>
    {events.map((ev, index) => <View key={`${ev.name}-${index}`} style={[styles.chip, { maxWidth: '100%', alignSelf: 'flex-start', paddingVertical: 4, minHeight: 28 }]}>
      <Glyph icon={ev.ok ? Check : X} size={14} color={ev.ok ? palette.soft : palette.danger} />
      <Text numberOfLines={2} style={[styles.listMeta, { flexShrink: 1, color: ev.ok ? palette.soft : palette.danger }]}>
        {ev.summary || ev.name}
      </Text>
    </View>)}
  </View>;
}

type Turn = {
  agentId: string; agentName: string; controller: AbortController;
  unsent?: string; before: ReadonlySet<string> | null;
};

export function Zots({
  client, hostName, visible, initialOverview = null, requestedAgent = null,
  onOverview, onBackgroundComplete, onUnauthorized, navigation,
}: {
  client: ZotClient;
  hostName: string;
  visible: boolean;
  initialOverview?: AutomationsOverview | null;
  requestedAgent?: ItemRequest | null;
  onOverview?: (overview: AutomationsOverview) => void;
  onBackgroundComplete?: (notice: { title: string; body: string; agentId: string }) => void;
  onUnauthorized: (error: unknown) => void;
  navigation: Navigation;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [overview, setOverview] = useState<AutomationsOverview | null>(initialOverview);
  const [selection, setSelection] = useState<{ id: string; nonce?: number }>(() => ({
    id: activeZotsOf(initialOverview)[0]?.id ?? '',
  }));
  // Resolve a notification on the first visible render. Never open or mark the
  // primary Zot read while waiting to find the requested one.
  const target = requestedAgent?.id && requestedAgent.nonce !== selection.nonce ? requestedAgent : selection;
  const selectedId = target.id;
  const [showDrawer, setShowDrawer] = useState(false);
  const [tab, setTab] = useState<'chat' | 'tasks'>('chat');
  const [threads, dispatch] = useReducer(updateZotThread, new Map());
  const [loadingOlder, setLoadingOlder] = useState('');
  const [atBottom, setAtBottom] = useState(true);
  const [running, setRunning] = useState<string | null>(null);
  const sending = running !== null;
  const [streamed, setStreamed] = useState('');
  const [streamTools, setStreamTools] = useState<ZotToolEvent[]>([]);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  // Inline response / steering state (keyed by message id in chat or goal id in tasks).
  const [respondingId, setRespondingId] = useState<string | null>(null);
  const [respondingNote, setRespondingNote] = useState('');

  // Unattended push webhook settings sheet.
  const [showSettings, setShowSettings] = useState(false);
  const [webhookDraft, setWebhookDraft] = useState(initialOverview?.settings.notify_webhook_url ?? '');
  const [webhookError, setWebhookError] = useState('');
  const [savingWebhook, setSavingWebhook] = useState(false);
  const settingsVisible = useRef(showSettings);
  settingsVisible.current = showSettings;
  const savedWebhook = useRef<{ request: number; url: string | null } | null>(null);

  const mounted = useRef(true);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const scroll = useRef<ScrollView>(null);
  const follower = useRef(createBottomFollower()).current;
  function followBottom() {
    follower.follow();
    setAtBottom(true);
  }
  const activeTurn = useRef<Turn | null>(null);
  const historyRead = useRef<AbortController | null>(null);
  const overviewRead = useRef(0);
  const unreadPage = useRef<{ id: string; through: string } | null>(null);
  const receipts = useRef(new Map<string, { through: string; request?: number; remaining?: number }>());
  const watchedJob = useRef<string | null>(null);
  const suspended = useRef(false);
  const selectedIdRef = useRef(selectedId);

  const agents = useMemo(() => activeZotsOf(overview), [overview]);
  const selectedAgent = useMemo(
    () => agents.find((agent) => agent.id === selectedId) ?? null,
    [agents, selectedId],
  );
  const agentId = selectedAgent?.id ?? '';
  const inChat = useRef(false);
  selectedIdRef.current = selectedId;
  inChat.current = visible && tab === 'chat' && !showDrawer && !showSettings;
  const thread = threads.get(agentId) ?? emptyThread;
  const messages = thread.messages ?? [];
  const replyingHere = running === agentId;
  const draft = thread.draft;
  const setDraft = (text: string) => dispatch({ type: 'edit', id: agentId, text });

  const agentGoals = useMemo(
    () => (overview?.goals ?? []).filter((goal) => !selectedAgent || goal.agent_id === selectedAgent.id),
    [overview, selectedAgent],
  );
  const activeGoalCount = useMemo(
    () => agentGoals.filter((goal) => goal.status === 'active' || goal.status === 'needs_input').length,
    [agentGoals],
  );
  const goalsById = useMemo(() => new Map(agentGoals.map(goal => [goal.id, goal])), [agentGoals]);
  const unreadCounts = overview?.unread_counts ?? {};

  function report(cause: unknown) {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    else setError(errorText(cause));
  }

  // Notify the parent after commit, never inside a React state updater.
  const publish = useRef(onOverview);
  publish.current = onOverview;
  useEffect(() => { if (overview) publish.current?.(overview); }, [overview]);

  async function refreshOverview(silent = false): Promise<AutomationsOverview | null> {
    const request = ++overviewRead.current;
    if (!silent) setBusy('Refreshing…');
    try {
      const next = await client.automationsOverview();
      if (!mounted.current || request !== overviewRead.current) return null;
      // The overview may have counted messages before a concurrent receipt
      // reached the host. Do not restore that badge when it arrives late.
      const unread_counts = { ...next.unread_counts };
      for (const [id, receipt] of receipts.current) {
        if (receipt.request === request && receipt.remaining != null) unread_counts[id] = receipt.remaining;
      }
      // A webhook save can finish while this overview is in flight. Keep
      // the saved URL and still accept new tasks, agents and unread counts.
      const saved = savedWebhook.current;
      const settings = saved?.request === request
        ? { ...next.settings, notify_webhook_url: saved.url } : next.settings;
      const merged = { ...next, unread_counts, settings };
      setOverview(merged);
      const first = activeZotsOf(merged)[0];
      if (first && !selectedIdRef.current) pick(first.id);
      return merged;
    } catch (cause) {
      if (mounted.current && !silent && request === overviewRead.current) report(cause);
      return null;
    } finally {
      if (mounted.current && !silent) setBusy((current) => current === 'Refreshing…' ? '' : current);
    }
  }

  // A page loaded behind the drawer is still unread. Acknowledge it only
  // after the chat renders at the bottom, including when the overlay closes.
  useEffect(() => {
    const page = unreadPage.current;
    if (!page || page.id !== agentId || !inChat.current || !follower.following()
      || suspended.current || AppState.currentState !== 'active') return;
    unreadPage.current = null;
    const { id, through } = page;
    receipts.current.set(id, page);
    void client.markZotMessagesRead(id, through).then(result => {
      if (!mounted.current || receipts.current.get(id) !== page) return;
      const remaining = result?.remaining_unread ?? 0;
      receipts.current.set(id, { through, request: overviewRead.current, remaining });
      setOverview(prev => prev && (prev.unread_counts?.[id] ?? 0) !== remaining
        ? { ...prev, unread_counts: { ...prev.unread_counts, [id]: remaining } } : prev);
    }, () => {
      if (mounted.current && receipts.current.get(id) === page && !unreadPage.current) unreadPage.current = page;
    });
  }, [client, visible, tab, agentId, showDrawer, showSettings, atBottom, thread.messages]);

  async function loadMessages(id: string, read = false, offset = 0) {
    if (!id || selectedIdRef.current !== id) return;
    historyRead.current?.abort();
    const controller = new AbortController();
    historyRead.current = controller;
    const current = () => mounted.current && !controller.signal.aborted && selectedIdRef.current === id;
    setLoadingOlder(offset ? id : '');
    try {
      const page = await client.zotMessagePage(id, 120, offset, controller.signal);
      if (!current()) return;
      if (!Array.isArray(page.data)) throw Error('The host did not return a message list.');
      if (read && !offset) {
        const last = page.data.findLast(msg => msg.agent_id === id && msg.role === 'assistant' && msg.read_at_ms == null);
        unreadPage.current = last?.id ? { id, through: last.id } : null;
      }
      dispatch({ type: 'loaded', id, page, older: offset > 0 });
      return page.data;
    } catch (cause) {
      if (!current()) return;
      if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
      else dispatch({ type: 'historyError', id, error: errorText(cause), older: offset > 0 });
    } finally {
      if (offset && mounted.current && historyRead.current === controller) setLoadingOlder('');
    }
  }

  function finishTurn(turn: Turn) {
    if (activeTurn.current !== turn) return;
    activeTurn.current = null;
    if (watchedJob.current) {
      cancelCompletionNotice(watchedJob.current);
      watchedJob.current = null;
    }
    if (mounted.current) {
      setRunning(null);
      setStreamed('');
      setStreamTools([]);
    }
  }

  function failedTurn(turn: Turn, cause: unknown) {
    if (!mounted.current || activeTurn.current !== turn) return;
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    const error = turn.controller.signal.aborted
      ? `Stopped waiting. ${turn.agentName} may still reply on ${hostName}.` : errorText(cause);
    dispatch({ type: 'failed', id: turn.agentId, error, unsent: turn.unsent });
  }

  async function followZotTurn(turn: Turn) {
    const { agentId: id, controller: { signal } } = turn;
    const wanted = () => mounted.current && activeTurn.current === turn && !signal.aborted;
    const check = (wait: number) => withReconnect({
      attempt: () => client.zotTurnActive(id, wait, signal),
      transient: cause => !(cause instanceof DaemonError) || cause.status === undefined,
      wanted,
    });
    try {
      let active = await check(0);
      while (active && wanted()) active = await check(20);
      if (!wanted()) return;
      const latest = selectedIdRef.current === id
        ? loadMessages(id, true)
        : turn.unsent ? client.zotMessagePage(id, 120, 0, signal).then(page => page.data) : undefined;
      void refreshOverview(true);
      const saved = await latest;
      if (wanted() && turn.unsent && !promptWasSaved(id, turn.unsent, turn.before, saved)) {
        dispatch({ type: 'failed', id, unsent: turn.unsent,
          error: 'Could not confirm delivery. Check the latest messages before sending again.' });
      }
    } catch (cause) {
      failedTurn(turn, cause);
    } finally {
      finishTurn(turn);
    }
  }

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      overviewRead.current++;
      historyRead.current?.abort();
      activeTurn.current?.controller.abort();
      activeTurn.current = null;
      if (watchedJob.current) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
    };
  }, [client]);

  useEffect(() => {
    if (!requestedAgent?.id) return;
    pick(requestedAgent.id, requestedAgent.nonce);
    setTab('chat');
    setShowDrawer(false);
    setShowSettings(false);
    requestedAgent.consume();
  }, [requestedAgent?.nonce]);

  useEffect(() => {
    if (visible) void refreshOverview(!!overview && !!selectedAgent);
  }, [visible, client, target.nonce]);

  useEffect(() => {
    if (!visible || !agentId || tab !== 'chat') return;
    followBottom();
    void loadMessages(agentId, true);
    return () => historyRead.current?.abort();
  }, [client, visible, tab, agentId, target.nonce]);

  // Register background completion watch when app backgrounds during a Zot turn,
  // and cancel + reload Zot messages on foreground resume.
  const resumeRef = useRef<() => void>(() => undefined);
  resumeRef.current = () => {
    if (watchedJob.current) {
      cancelCompletionNotice(watchedJob.current);
      watchedJob.current = null;
    }
    const previous = activeTurn.current;
    if (previous) {
      // The old stream may end after the replacement watch starts.
      const follow = { ...previous, controller: new AbortController() };
      activeTurn.current = follow;
      previous.controller.abort();
      void followZotTurn(follow);
      return;
    }
    const id = selectedIdRef.current;
    if (!visibleRef.current) return;
    void refreshOverview(true);
    if (id && id === agentId && inChat.current) void loadMessages(id, true);
  };

  useEffect(() => {
    const listener = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        const resuming = suspended.current;
        suspended.current = false;
        if (resuming) resumeRef.current();
      } else if (state === 'background') {
        suspended.current = true;
        const running = activeTurn.current;
        if (running) {
          const jobId = `zot:${running.agentId}`;
          watchedJob.current = jobId;
          noticeWhenDone(
            jobId,
            client.zotTurnWatch(running.agentId),
            `${running.agentName} replied`,
            'Tap to view the update.',
            { screen: 'zots', targetId: running.agentId, account: navigation.account },
          );
        }
      }
    });
    return () => listener.remove();
  }, [client, navigation.account]);

  async function sendMessage(textOverride?: string) {
    const agent = selectedAgent;
    const content = (textOverride ?? draft).trim();
    if (!agent || !content || activeTurn.current) return;
    setError('');
    setNotice('');
    dispatch({ type: 'sending', id: agent.id, keepDraft: textOverride !== undefined });
    Keyboard.dismiss();
    followBottom();

    const turn: Turn = {
      agentId: agent.id, agentName: agent.name, controller: new AbortController(),
      unsent: textOverride === undefined ? draft : undefined,
      before: thread.messages && new Set(thread.messages.map(message => message.id)),
    };
    activeTurn.current = turn;
    allowCompletionNotice();
    setRunning(agent.id);
    setStreamed('');
    setStreamTools([]);

    let preview = '';
    try {
      await client.streamZotMessage(
        agent.id,
        content,
        event => {
          if (!mounted.current || activeTurn.current !== turn || turn.controller.signal.aborted) return;
          if (event.type === 'user_message' || event.type === 'assistant_message') {
            if (event.message.agent_id !== agent.id) return;
            turn.unsent = undefined;
            if (selectedIdRef.current === agent.id) {
              historyRead.current?.abort();
              setLoadingOlder('');
            }
            dispatch({ type: 'committed', id: agent.id, message: event.message });
            if (event.type === 'assistant_message') {
              preview = event.message.content || preview;
              setStreamed('');
              setStreamTools([]);
            }
          } else if (event.type === 'delta') {
            preview += event.content;
            setStreamed(preview);
          } else if (event.type === 'tool') {
            setStreamTools(prev => [...prev, event.event]);
          }
        },
        { signal: turn.controller.signal },
      );
      if (!mounted.current || activeTurn.current !== turn) return;
      // The saved reply is already on screen. A slow overview or history read
      // must not keep Stop waiting visible or block the next draft.
      finishTurn(turn);
      void refreshOverview(true);
      void loadMessages(agent.id, true);
      if ((!inChat.current || selectedIdRef.current !== agent.id) && AppState.currentState === 'active') {
        onBackgroundComplete?.({
          title: `${agent.name} replied`,
          body: (preview || 'Tap to view the reply.').replace(/\s+/g, ' ').trim().slice(0, 120),
          agentId: agent.id,
        });
      }
    } catch (cause) {
      failedTurn(turn, cause);
    } finally {
      finishTurn(turn);
    }
  }

  function stopReply() {
    const turn = activeTurn.current;
    if (!turn) return;
    turn.controller.abort();
    failedTurn(turn, null);
    finishTurn(turn);
  }

  async function mutateGoal(label: string, action: () => Promise<void>) {
    setError('');
    setNotice('');
    setBusy(label);
    try {
      await action();
      if (!mounted.current) return;
      await refreshOverview(true);
      if (selectedAgent) await loadMessages(selectedAgent.id, visibleRef.current);
    } catch (cause) {
      if (mounted.current) report(cause);
    } finally {
      if (mounted.current) setBusy('');
    }
  }

  function openNotifications() {
    setWebhookError('');
    setWebhookDraft(overview?.settings.notify_webhook_url ?? '');
    setShowSettings(true);
  }

  async function saveWebhook(nextUrl: string | null) {
    if (savingWebhook) return;
    setError('');
    setNotice('');
    setWebhookError('');
    setSavingWebhook(true);
    try {
      const updated = await client.updateAutomationSettings({ notify_webhook_url: nextUrl });
      if (!mounted.current) return;
      savedWebhook.current = { request: overviewRead.current, url: updated.notify_webhook_url ?? null };
      setOverview(prev => prev && { ...prev, settings: { ...prev.settings, ...updated } });
      setWebhookDraft(updated.notify_webhook_url ?? '');
      setNotice(nextUrl ? 'Push webhook saved.' : 'Push webhook cleared.');
      setShowSettings(false);
    } catch (cause) {
      if (!mounted.current) return;
      if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
      else if (settingsVisible.current) setWebhookError(errorText(cause));
      else setError(errorText(cause));
    } finally {
      if (mounted.current) setSavingWebhook(false);
    }
  }

  const openDrawer = () => { Keyboard.dismiss(); setShowDrawer(true); };
  function pick(id: string, nonce?: number) {
    selectedIdRef.current = id;
    setSelection(previous => ({ id, nonce: nonce ?? previous.nonce }));
    setRespondingId(null);
    setRespondingNote('');
    setError('');
    setNotice('');
  }
  // Streaming tokens and new composer input do not change the saved rows.
  const goalAction = useRef(mutateGoal);
  goalAction.current = mutateGoal;
  const savedRows = useMemo(() => !selectedAgent || tab !== 'chat' ? null : messages.map((msg) => {
    const isUser = msg.role === 'user';
    const isProactive = msg.kind === 'proactive' || msg.kind === 'needs_input' || msg.kind === 'task_update';
    const linkedGoal = msg.goal_id ? goalsById.get(msg.goal_id) : undefined;
    const isPendingInput = msg.kind === 'needs_input' && linkedGoal?.status === 'needs_input';
    const isResolvedInput = msg.kind === 'needs_input' && !isPendingInput;
    const stamp = formatLocalTimestamp(msg.created_at_ms || msg.created_at);

    if (isUser) {
      return <View key={msg.id} style={{ gap: 4, alignItems: 'flex-end' }}>
        <View style={styles.userBubble}><Text selectable style={styles.body}>{msg.content}</Text></View>
        {stamp ? <Text style={styles.listMeta}>{stamp}</Text> : null}
      </View>;
    }

    return <View key={msg.id} style={styles.assistant}>
      <View style={[styles.row, { gap: 6 }]}>
        <Text style={[styles.label, { color: palette.text }]}>{selectedAgent.name}</Text>
        {isPendingInput ? <Badge label="Needs your input" tone="accent" /> : isResolvedInput ? <Badge label="Input resolved" />
          : isProactive ? <Badge label="Proactive update" tone="accent" /> : null}
      </View>

      <ToolChips events={msg.tool_events} />

      {isPendingInput ? <View style={[styles.card, { borderColor: palette.accent }]}><Markdown text={msg.content} /></View>
        : <View style={isResolvedInput && { opacity: 0.78 }}><Markdown text={msg.content} /></View>}

      {isPendingInput && linkedGoal ? <View style={{ gap: 8 }}>
        <View style={styles.row}>
          <Action small
            label={respondingId === msg.id ? 'Cancel' : 'Respond & Resume'}
            disabled={!!busy}
            onPress={() => {
              if (respondingId === msg.id) {
                setRespondingId(null);
                setRespondingNote('');
              } else {
                setRespondingId(msg.id);
                setRespondingNote(linkedGoal.steering_note ?? '');
              }
            }}
          />
          <Action small
            label="Resume & Run Now"
            quiet
            disabled={!!busy}
            onPress={() => void goalAction.current(`Resuming ${linkedGoal.title}…`, async () => {
              await client.updateGoal(linkedGoal.id, { status: 'active' });
              await client.runGoal(linkedGoal.id);
              setNotice(`Resumed and ran ${linkedGoal.title}.`);
            })}
          />
        </View>
        {respondingId === msg.id ? <View style={[styles.row, { alignItems: 'stretch' }]}>
          <TextInput
            accessibilityLabel="Response to resume task"
            style={[styles.input, styles.flex]}
            placeholder="Reply to resume this task…"
            value={respondingNote}
            onChangeText={setRespondingNote}
          />
          <Action small
            label="Send"
            disabled={!respondingNote.trim() || !!busy}
            onPress={() => void goalAction.current(`Steering ${linkedGoal.title}…`, async () => {
              await client.steerGoal(linkedGoal.id, respondingNote.trim());
              setRespondingId(null);
              setRespondingNote('');
              setNotice(`Resumed ${linkedGoal.title} with your response.`);
            })}
          />
        </View> : null}
      </View> : null}

      <Text style={styles.listMeta}>
        {[msg.model, stamp].filter(Boolean).join(' · ')}
      </Text>
    </View>;
  }), [selectedAgent, tab, messages, goalsById, palette, styles, respondingId, respondingNote, busy, client]);

  const unreadElsewhere = agents.some(({ id }) => id !== selectedAgent?.id && (unreadCounts[id] ?? 0) > 0);

  return <KeyboardScreen onEdgeSwipe={openDrawer}>
    <Header left={<View>
      <IconButton filled icon={Menu} label={unreadElsewhere ? 'Menu, unread messages' : 'Menu'} onPress={openDrawer} />
      {unreadElsewhere ? <View pointerEvents="none" style={{ position: 'absolute', top: 1, right: 1, width: 10, height: 10, borderRadius: 5, backgroundColor: palette.accent }} /> : null}
    </View>} title={selectedAgent ? selectedAgent.name : 'Zots'}
      right={<IconButton filled icon={Bell} size={19} label="Zot notifications" disabled={!overview || savingWebhook} onPress={openNotifications} />} />

    <View style={{ paddingHorizontal: 16, paddingTop: 2, paddingBottom: 6 }}>
      <Segmented label="View" value={tab} onChange={setTab} options={[['chat', 'Chat'], ['tasks', `Tasks${activeGoalCount > 0 ? `  ${activeGoalCount}` : ''}`]]} />
    </View>

    {error ? <ErrorText message={error} style={{ marginHorizontal: 14, marginTop: 6 }} /> : null}
    {notice ? <Text accessibilityLiveRegion="polite" style={[styles.listMeta, { marginHorizontal: 14, marginTop: 6, color: palette.accent }]}>
      {notice}
    </Text> : null}
    {busy ? <Busy inline label={busy} /> : null}

    {!selectedAgent ? busy ? null : <EmptyState icon={Orbit}
      title={selectedId ? 'This Zot is unavailable' : error ? 'Could not load Zots' : 'No active Zots'}>
      <Text style={styles.emptyText}>{selectedId
        ? `Refresh or choose another Zot from the menu on ${hostName}.`
        : error ? `Check your connection to ${hostName}.`
          : `Enable Zots on ${hostName} in the desktop app to chat with them here.`}</Text>
      <Action quiet label="Refresh" onPress={() => { setError(''); void refreshOverview(); }} />
    </EmptyState> : tab === 'chat' ? <>
      {thread.historyError ? <View style={[styles.field, { paddingHorizontal: 14 }]}>
        <ErrorText message={thread.historyError} />
        <Action quiet small label="Retry" disabled={loadingOlder === agentId}
          onPress={() => void loadMessages(agentId, !thread.olderError, thread.olderError ? messages.length : 0)} />
      </View> : null}
      {thread.sendError ? <View style={[styles.inline, { paddingHorizontal: 14, marginTop: 6 }]}>
        <ErrorText message={thread.sendError} style={styles.flex} />
        <IconButton icon={X} size={17} label="Dismiss message" onPress={() => dispatch({ type: 'dismissSendError', id: agentId })} />
      </View> : null}
      {thread.messages === null && !replyingHere ? <View style={styles.flex}>
        {thread.historyError ? null : <Busy label="Loading messages…" />}
      </View> : messages.length === 0 && !replyingHere ? <EmptyState icon={Orbit} title={selectedAgent.name}>
        <Text style={styles.emptyText}>
          {selectedAgent.role_description || `Connected to ${selectedAgent.name} on ${hostName}.`}
        </Text>
        <Action
          disabled={sending}
          label={agentGoals.length === 0 ? 'Set up my first ongoing task' : 'Summarize current tasks'}
          quiet
          onPress={() => void sendMessage(
            agentGoals.length === 0
              ? 'Help me set up my first ongoing task'
              : 'Summarize the tasks you are currently tracking',
          )}
        />
      </EmptyState> : <View style={styles.flex}><ScrollView key={agentId} ref={scroll} style={styles.flex} contentContainerStyle={styles.messages}
        maintainVisibleContentPosition={{ minIndexForVisible: 1 }}
        onContentSizeChange={() => { if (follower.following()) scroll.current?.scrollToEnd({ animated: false }); }}
        scrollEventThrottle={64}
        onScroll={({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) => {
          follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height });
          setAtBottom(follower.following());
        }}
        keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
        <View collapsable={false}>
          {thread.hasMore ? <Action quiet small label={loadingOlder === agentId ? 'Loading older messages…' : 'Load older messages'}
            disabled={loadingOlder === agentId} onPress={() => void loadMessages(agentId, false, messages.length)} /> : null}
        </View>
        {savedRows}

        {replyingHere ? <View style={styles.assistant}>
          <Text style={[styles.label, { color: palette.text }]}>{selectedAgent.name}</Text>
          <ToolChips events={streamTools} />
          {streamed ? <Markdown text={streamed} /> : null}
          <Busy inline label={`${selectedAgent.name} is replying…`} />
        </View> : null}
      </ScrollView>
        {atBottom ? null : <JumpToLatest onPress={() => {
          followBottom();
          scroll.current?.scrollToEnd({ animated: true });
        }} />}
      </View>}

      {running && !replyingHere ? <View style={[styles.inline, { paddingHorizontal: 14 }]}>
        <Text style={[styles.listMeta, styles.flex]}>{activeTurn.current?.agentName} is replying…</Text>
        <Action small quiet label="View reply" onPress={() => pick(running)} />
      </View> : null}
      <Composer input={<TextInput accessibilityLabel={`Message ${selectedAgent.name}`} placeholder={`Message ${selectedAgent.name}`}
        style={styles.composeInput} value={draft} onChangeText={setDraft} multiline />}
        actions={replyingHere ? <StopButton label="Stop waiting" onPress={stopReply} />
          : <SendButton label="Send message" disabled={sending || !draft.trim()} onPress={() => void sendMessage()} />} />
    </> : <ScrollView style={styles.flex} contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {agentGoals.length === 0 ? <View style={styles.card}>
        <Text style={styles.body}>No ongoing tasks yet</Text>
        <Text style={styles.listMeta}>Ask {selectedAgent.name} in Chat to start tracking a recurring goal or task.</Text>
      </View> : agentGoals.map((goal) => {
        const needsInput = goal.status === 'needs_input';
        const isPaused = goal.status === 'paused';
        const isCompleted = goal.status === 'completed';
        const lastReview = formatLocalTimestamp(goal.last_review_at_ms);
        const steerKey = `goal:${goal.id}`;
        return <View key={goal.id} style={[styles.card, needsInput && { borderColor: palette.accent }]}>
          <View style={[styles.row, { justifyContent: 'space-between' }]}>
            <Text style={[styles.body, styles.flex, { fontWeight: '600' }]}>{goal.title}</Text>
            <Badge label={needsInput ? 'Needs input' : goal.status} tone={needsInput ? 'accent' : 'plain'} />
          </View>
          {goal.progress_summary ? <Text style={styles.listMeta}>{goal.progress_summary}</Text> : null}
          {goal.steering_note ? <Text style={[styles.listMeta, { color: palette.soft }]}>Note: {goal.steering_note}</Text> : null}
          <Text style={styles.listMeta}>
            {[formatCadence(goal.cadence_minutes), lastReview ? `Last check ${lastReview}` : 'Not checked yet'].join(' · ')}
          </Text>
          {goal.status === 'active' && goal.next_review_at_ms != null ? (
            <Text style={styles.listMeta}>
              {goal.next_review_at_ms <= Date.now()
                ? 'Review due'
                : `Next review ${formatLocalTimestamp(goal.next_review_at_ms)}`}
            </Text>
          ) : null}
          {!isCompleted ? <View style={styles.row}>
            <Action small
              label={respondingId === steerKey ? 'Cancel' : needsInput ? 'Respond & Resume' : 'Steer'}
              quiet={!needsInput}
              disabled={!!busy}
              onPress={() => {
                if (respondingId === steerKey) {
                  setRespondingId(null);
                  setRespondingNote('');
                } else {
                  setRespondingId(steerKey);
                  setRespondingNote(goal.steering_note ?? '');
                }
              }}
            />
            <Action small
              label="Run now"
              quiet
              disabled={!!busy}
              onPress={() => void mutateGoal(`Running ${goal.title}…`, async () => {
                if (needsInput || isPaused) {
                  await client.updateGoal(goal.id, { status: 'active' });
                }
                await client.runGoal(goal.id);
                setNotice(`Started ${goal.title}.`);
              })}
            />
            <Action small
              label={isPaused || needsInput ? 'Resume' : 'Pause'}
              quiet
              disabled={!!busy}
              onPress={() => void mutateGoal(`${isPaused || needsInput ? 'Resuming' : 'Pausing'} ${goal.title}…`, async () => {
                await client.updateGoal(goal.id, { status: isPaused || needsInput ? 'active' : 'paused' });
              })}
            />
          </View> : null}
          {respondingId === steerKey ? <View style={[styles.row, { alignItems: 'stretch' }]}>
            <TextInput
              accessibilityLabel={`Steer ${goal.title}`}
              style={[styles.input, styles.flex]}
              placeholder={needsInput ? 'Reply to resume this task…' : 'Guidance for the next check-in…'}
              value={respondingNote}
              onChangeText={setRespondingNote}
            />
            <Action small
              label="Save"
              disabled={!respondingNote.trim() || !!busy}
              onPress={() => void mutateGoal(`Updating ${goal.title}…`, async () => {
                await client.steerGoal(goal.id, respondingNote.trim());
                setRespondingId(null);
                setRespondingNote('');
                setNotice(`Saved note for ${goal.title}.`);
              })}
            />
          </View> : null}
        </View>;
      })}

      <Text style={styles.section}>Unattended push alerts</Text>
      <View style={styles.card}>
        <Text style={styles.body}>Push webhook URL</Text>
        <Text style={styles.listMeta}>
          {overview?.settings.notify_webhook_url
            ? 'Scheduled Zot updates go to your saved webhook.'
            : 'Optional webhook (such as ntfy.sh or Pushover) so scheduled Zot updates can notify your phone even when Brazier is closed.'}
        </Text>
        <Action label={overview?.settings.notify_webhook_url ? 'Edit webhook URL' : 'Set webhook URL'} quiet disabled={savingWebhook} onPress={openNotifications} />
      </View>
    </ScrollView>}

    <Sheet title="Zot notifications" visible={showSettings} onClose={() => setShowSettings(false)}>
      <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled">
        <Text style={styles.body}>Unattended push webhook URL</Text>
        <Text style={styles.listMeta}>
          Optional URL (for example an ntfy.sh topic or Pushover webhook) that {hostName} can POST to when scheduled Zot updates or input requests happen while this app is closed.
        </Text>
        <TextInput
          accessibilityLabel="Unattended push webhook URL"
          style={styles.input}
          value={webhookDraft}
          onChangeText={text => { setWebhookDraft(text); setWebhookError(''); }}
          placeholder="https://ntfy.sh/your-topic"
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          editable={!savingWebhook}
          returnKeyType="done"
          onSubmitEditing={() => { if (webhookDraft.trim()) void saveWebhook(webhookDraft.trim()); }}
        />
        {webhookError ? <ErrorText message={webhookError} /> : null}
        <View style={styles.row}>
          <Action
            label={savingWebhook ? 'Saving…' : 'Save'}
            disabled={savingWebhook || !webhookDraft.trim()}
            onPress={() => void saveWebhook(webhookDraft.trim())}
          />
          {overview?.settings.notify_webhook_url ? <Action
            label="Clear"
            quiet
            disabled={savingWebhook}
            onPress={() => void saveWebhook(null)}
          /> : null}
        </View>
      </ScrollView>
    </Sheet>
    <WorkspaceDrawer open={showDrawer} onClose={() => setShowDrawer(false)} navigation={navigation} current="zots" busy={sending} title="Your Zots">
      <ScrollView style={styles.flex} contentContainerStyle={{ paddingHorizontal: 12, paddingTop: 6, paddingBottom: 12, gap: 2 }}>
        {agents.map((agent) => {
          const on = agent.id === selectedAgent?.id;
          const unread = unreadCounts[agent.id] ?? 0;
          return <Pressable key={agent.id} accessibilityRole="button" accessibilityState={{ selected: on }}
            accessibilityLabel={unread ? `${agent.name}, ${unread} unread` : agent.name}
            style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', gap: 10, minHeight: 46, paddingHorizontal: 12, borderRadius: 13 }, (on || pressed) && styles.raisedCard]}
            onPress={() => { pick(agent.id); setShowDrawer(false); }}>
            <Text numberOfLines={1} style={[styles.listText, on && { fontWeight: '600' }]}>{agent.name}</Text>
            {unread > 0 ? <Text style={[styles.badge, { color: palette.onAccent, backgroundColor: palette.accent }]}>{unread}</Text> : null}
          </Pressable>;
        })}
        <Pressable accessibilityRole="button" disabled={!!busy} style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', gap: 10, minHeight: 46, paddingHorizontal: 12, borderRadius: 13 }, pressed && styles.raisedCard, !!busy && styles.disabled]}
          onPress={() => { void refreshOverview(); if (selectedAgent) void loadMessages(selectedAgent.id, true).catch(report); }}>
          <Glyph icon={RefreshCw} size={16} color={palette.muted} /><Text style={styles.listMeta}>{busy || 'Refresh'}</Text>
        </Pressable>
      </ScrollView>
    </WorkspaceDrawer>
  </KeyboardScreen>;
}
