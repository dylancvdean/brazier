import { useEffect, useMemo, useRef, useState } from 'react';
import { AppState, Keyboard, Pressable, ScrollView, Text, TextInput, View } from 'react-native';
import {
  DaemonError,
  type AutomationSettings,
  type AutomationsOverview,
  type PersistentAgent,
  type PersistentGoal,
  type ZotMessage,
  type ZotToolEvent,
  type ZotTurnWatch,
} from './api.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { createBottomFollower } from './bottomFollower.ts';
import { Markdown } from './Markdown.tsx';
import { withReconnect } from './reconnect.ts';
import { useTheme } from './theme.ts';
import {
  Action, barTextScale, Busy, dragDismiss, ErrorText, errorText, IconButton, KeyboardScreen, Sheet, useStyles,
} from './ui.tsx';

export type ZotClient = {
  automationsOverview(): Promise<AutomationsOverview>;
  zotMessages(agentId: string, limit?: number): Promise<ZotMessage[]>;
  markZotMessagesRead(agentId: string): Promise<{ marked_read: number }>;
  streamZotMessage(
    agentId: string,
    content: string,
    onEvent: (event: import('./api.ts').ZotChatStreamEvent) => void,
    options?: { model?: string | null; signal?: AbortSignal },
  ): Promise<void>;
  zotTurnWatch(agentId: string): ZotTurnWatch;
  zotTurnActive(agentId: string, waitSeconds?: number): Promise<boolean>;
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

function formatCadence(minutes: number): string {
  if (minutes < 60) return `Every ${minutes}m`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `Every ${hours}h`;
  const days = Math.round(hours / 24);
  return `Every ${days}d`;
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
      <Text numberOfLines={2} style={[styles.listMeta, { color: ev.ok ? palette.soft : palette.danger }]}>
        {ev.ok ? '✓' : '✕'} {ev.summary || ev.name}
      </Text>
    </View>)}
  </View>;
}

export function Zots({
  client, hostName, visible, initialOverview = null, requestedAgent = null,
  onOverview, onBackgroundComplete, onUnauthorized, onClose,
}: {
  client: ZotClient;
  hostName: string;
  visible: boolean;
  initialOverview?: AutomationsOverview | null;
  requestedAgent?: { id: string; nonce: number } | null;
  onOverview?: (overview: AutomationsOverview) => void;
  onBackgroundComplete?: (notice: { title: string; body: string; agentId: string }) => void;
  onUnauthorized: (error: unknown) => void;
  onClose: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [overview, setOverview] = useState<AutomationsOverview | null>(initialOverview);
  const [selectedId, setSelectedId] = useState<string>(() => activeZotsOf(initialOverview)[0]?.id ?? '');
  const [tab, setTab] = useState<'chat' | 'tasks'>('chat');
  const [messages, setMessages] = useState<ZotMessage[]>([]);
  const [draft, setDraft] = useState('');
  const [sending, setSending] = useState(false);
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
  const [savingWebhook, setSavingWebhook] = useState(false);

  const mounted = useRef(true);
  const visibleRef = useRef(visible);
  visibleRef.current = visible;
  const scroll = useRef<ScrollView>(null);
  const follower = useRef(createBottomFollower()).current;
  const currentTurn = useRef<AbortController | null>(null);
  const activeTurn = useRef<{ agentId: string; agentName: string } | null>(null);
  const watchedJob = useRef<string | null>(null);
  const detached = useRef(false);
  const suspended = useRef(false);
  const selectedIdRef = useRef(selectedId);
  selectedIdRef.current = selectedId;

  const agents = useMemo(() => activeZotsOf(overview), [overview]);
  const selectedAgent = useMemo(
    () => agents.find((agent) => agent.id === selectedId) ?? agents[0] ?? null,
    [agents, selectedId],
  );
  const agentGoals = useMemo(
    () => (overview?.goals ?? []).filter((goal) => !selectedAgent || goal.agent_id === selectedAgent.id),
    [overview, selectedAgent],
  );
  const activeGoalCount = useMemo(
    () => agentGoals.filter((goal) => goal.status === 'active' || goal.status === 'needs_input').length,
    [agentGoals],
  );
  const unreadCounts = overview?.unread_counts ?? {};

  function report(cause: unknown) {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    else setError(errorText(cause));
  }

  async function refreshOverview(silent = false): Promise<AutomationsOverview | null> {
    if (!silent) setBusy('Refreshing…');
    try {
      const next = await client.automationsOverview();
      if (!mounted.current) return null;
      setOverview(next);
      onOverview?.(next);
      setWebhookDraft((current) => showSettings ? current : (next.settings.notify_webhook_url ?? ''));
      const activeList = activeZotsOf(next);
      if (activeList.length && !activeList.some((agent) => agent.id === selectedIdRef.current)) {
        setSelectedId(activeList[0]!.id);
      }
      return next;
    } catch (cause) {
      if (mounted.current && !silent) report(cause);
      return null;
    } finally {
      if (mounted.current && !silent) setBusy((current) => current === 'Refreshing…' ? '' : current);
    }
  }

  async function loadMessages(agentId: string, markRead = false): Promise<ZotMessage[]> {
    if (!agentId) return [];
    const list = await client.zotMessages(agentId, 120);
    if (!mounted.current) return list;
    if (selectedIdRef.current === agentId) {
      setMessages(list);
    }
    if (markRead && visibleRef.current && list.some((msg) => msg.role === 'assistant' && msg.read_at_ms == null)) {
      void client.markZotMessagesRead(agentId).then(() => {
        if (!mounted.current) return;
        setOverview((prev) => {
          if (!prev) return prev;
          const next = {
            ...prev,
            unread_counts: { ...(prev.unread_counts ?? {}), [agentId]: 0 },
          };
          onOverview?.(next);
          return next;
        });
      }, () => undefined);
    }
    return list;
  }

  async function followZotTurn(agentId: string): Promise<void> {
    let active = await withReconnect({
      attempt: () => client.zotTurnActive(agentId, 0),
      transient: (cause) => !(cause instanceof DaemonError) || cause.status === undefined,
      wanted: () => mounted.current && selectedIdRef.current === agentId,
    }).catch(() => false);
    if (active && mounted.current) {
      setSending(true);
    }
    try {
      for (let failures = 0; active && mounted.current && selectedIdRef.current === agentId;) {
        try {
          active = await client.zotTurnActive(agentId, 20);
          failures = 0;
        } catch (cause) {
          if ((cause instanceof DaemonError && cause.status !== undefined) || (failures += 1) > 12) break;
          await new Promise((resolve) => setTimeout(resolve, 1500));
        }
      }
      if (!mounted.current) return;
      await Promise.all([refreshOverview(true), loadMessages(agentId, visibleRef.current)]);
    } finally {
      if (mounted.current) setSending(false);
    }
  }

  useEffect(() => {
    mounted.current = true;
    void refreshOverview();
    return () => {
      mounted.current = false;
      currentTurn.current?.abort();
      if (watchedJob.current) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
    };
  }, [client]);

  // Reload whenever screen becomes visible or the selected Zot changes.
  useEffect(() => {
    if (!visible) return;
    void refreshOverview(true);
    const id = selectedAgent?.id;
    if (id) {
      follower.follow();
      void loadMessages(id, true).catch(report);
    }
  }, [visible, selectedAgent?.id]);

  // Handle deep-link navigation to a specific Zot (e.g., notification tap or in-app banner).
  useEffect(() => {
    if (!requestedAgent?.id) return;
    setSelectedId(requestedAgent.id);
    setTab('chat');
    follower.follow();
    void Promise.all([refreshOverview(true), loadMessages(requestedAgent.id, true)]).catch(() => undefined);
  }, [requestedAgent?.nonce]);

  // Register background completion watch when app backgrounds during a Zot turn,
  // and cancel + reload Zot messages on foreground resume.
  const resumeRef = useRef<() => void>(() => undefined);
  resumeRef.current = () => {
    if (watchedJob.current) {
      cancelCompletionNotice(watchedJob.current);
      watchedJob.current = null;
    }
    const turn = currentTurn.current;
    const running = activeTurn.current;
    if (running && turn) {
      detached.current = true;
      turn.abort();
      void followZotTurn(running.agentId);
      return;
    }
    const id = selectedIdRef.current;
    if (id) {
      void Promise.all([refreshOverview(true), loadMessages(id, visibleRef.current)]).catch(() => undefined);
    }
  };

  useEffect(() => {
    const listener = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        if (suspended.current) resumeRef.current();
        suspended.current = false;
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
            { screen: 'zots', targetId: running.agentId },
          );
        }
      }
    });
    return () => listener.remove();
  }, [client]);

  async function sendMessage(textOverride?: string) {
    const agent = selectedAgent;
    const content = (textOverride ?? draft).trim();
    if (!agent || !content || sending) return;
    setError('');
    setNotice('');
    if (textOverride === undefined) setDraft('');
    Keyboard.dismiss();
    follower.follow();

    const turn = new AbortController();
    currentTurn.current = turn;
    activeTurn.current = { agentId: agent.id, agentName: agent.name };
    allowCompletionNotice();
    setSending(true);
    setStreamed('');
    setStreamTools([]);

    let assistantReply: ZotMessage | null = null;
    let streamedText = '';
    try {
      await client.streamZotMessage(
        agent.id,
        content,
        (event) => {
          if (!mounted.current) return;
          if (event.type === 'user_message') {
            setMessages((prev) => prev.some((m) => m.id === event.message.id) ? prev : [...prev, event.message]);
          } else if (event.type === 'delta') {
            streamedText += event.content;
            setStreamed(streamedText);
          } else if (event.type === 'tool') {
            setStreamTools((prev) => [...prev, event.event]);
          } else if (event.type === 'assistant_message') {
            assistantReply = event.message;
            setMessages((prev) => prev.some((m) => m.id === event.message.id) ? prev : [...prev, event.message]);
            setStreamed('');
            setStreamTools([]);
          }
        },
        { signal: turn.signal },
      );

      if (!mounted.current) return;
      await Promise.all([refreshOverview(true), loadMessages(agent.id, visibleRef.current)]);

      if (!visibleRef.current && AppState.currentState === 'active') {
        const rawPreview = (assistantReply as ZotMessage | null)?.content || streamedText || 'Tap to view the reply.';
        const preview = rawPreview.replace(/\s+/g, ' ').trim().slice(0, 120);
        onBackgroundComplete?.({
          title: `${agent.name} replied`,
          body: preview || 'Tap to view the reply.',
          agentId: agent.id,
        });
      }
    } catch (cause) {
      if (!mounted.current) return;
      if (detached.current) {
        // Handled by followZotTurn on foreground resume.
        return;
      }
      if (!turn.signal.aborted) {
        report(cause);
      }
    } finally {
      if (currentTurn.current === turn) currentTurn.current = null;
      if (activeTurn.current?.agentId === agent.id) activeTurn.current = null;
      if (watchedJob.current === `zot:${agent.id}`) {
        cancelCompletionNotice(watchedJob.current);
        watchedJob.current = null;
      }
      detached.current = false;
      if (mounted.current) {
        setSending(false);
        setStreamed('');
        setStreamTools([]);
      }
    }
  }

  function stopReply() {
    currentTurn.current?.abort();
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

  async function saveWebhook(nextUrl: string | null) {
    setError('');
    setNotice('');
    setSavingWebhook(true);
    try {
      const updated = await client.updateAutomationSettings({ notify_webhook_url: nextUrl });
      if (!mounted.current) return;
      setOverview((prev) => {
        if (!prev) return prev;
        const next = { ...prev, settings: { ...prev.settings, ...updated } };
        onOverview?.(next);
        return next;
      });
      setWebhookDraft(updated.notify_webhook_url ?? '');
      setNotice(nextUrl ? 'Push webhook saved.' : 'Push webhook cleared.');
      setShowSettings(false);
    } catch (cause) {
      if (mounted.current) report(cause);
    } finally {
      if (mounted.current) setSavingWebhook(false);
    }
  }

  return <KeyboardScreen>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back to chat" onPress={onClose} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>
        {selectedAgent ? selectedAgent.name : 'Zots'}
      </Text>
      <IconButton glyph="⚙" label="Zot notifications" onPress={() => {
        setWebhookDraft(overview?.settings.notify_webhook_url ?? '');
        setShowSettings(true);
      }} />
      <IconButton glyph="↻" label="Refresh Zots" disabled={!!busy} onPress={() => {
        void refreshOverview();
        if (selectedAgent) void loadMessages(selectedAgent.id, true).catch(report);
      }} />
    </View>

    {agents.length > 0 ? <ScrollView horizontal showsHorizontalScrollIndicator={false}
      style={{ flexGrow: 0, borderBottomWidth: 1, borderColor: palette.line }}
      contentContainerStyle={{ paddingHorizontal: 12, paddingVertical: 8, gap: 8, alignItems: 'center' }}>
      {agents.map((agent) => {
        const on = agent.id === selectedAgent?.id;
        const unread = unreadCounts[agent.id] ?? 0;
        return <Pressable key={agent.id} accessibilityRole="button" accessibilityState={{ selected: on }}
          style={[styles.chip, on && { backgroundColor: palette.accentSoft, borderColor: palette.accent }]}
          onPress={() => {
            setSelectedId(agent.id);
            setRespondingId(null);
            setRespondingNote('');
          }}>
          <Text numberOfLines={1} style={[styles.chipText, on && { color: palette.accent }]}>
            {agent.name}{agent.is_primary ? '' : ' · Zot'}
          </Text>
          {unread > 0 ? <View style={{
            marginLeft: 6, minWidth: 18, height: 18, borderRadius: 9, paddingHorizontal: 5,
            backgroundColor: palette.accent, alignItems: 'center', justifyContent: 'center',
          }}>
            <Text style={{ color: palette.onAccent, fontSize: 11, fontWeight: '700' }}>{unread}</Text>
          </View> : null}
        </Pressable>;
      })}
    </ScrollView> : null}

    <View style={{ paddingHorizontal: 14, paddingTop: 10, paddingBottom: 4 }}>
      <View style={styles.segment}>
        <Pressable accessibilityRole="button" accessibilityState={{ selected: tab === 'chat' }}
          style={[styles.segmentItem, tab === 'chat' && styles.segmentOn]} onPress={() => setTab('chat')}>
          <Text style={[styles.segmentText, tab === 'chat' && styles.segmentTextOn]}>Chat</Text>
        </Pressable>
        <Pressable accessibilityRole="button" accessibilityState={{ selected: tab === 'tasks' }}
          style={[styles.segmentItem, tab === 'tasks' && styles.segmentOn]} onPress={() => setTab('tasks')}>
          <Text style={[styles.segmentText, tab === 'tasks' && styles.segmentTextOn]}>
            Tasks{activeGoalCount > 0 ? ` (${activeGoalCount})` : ''}
          </Text>
        </Pressable>
      </View>
    </View>

    {error ? <ErrorText message={error} style={{ marginHorizontal: 14, marginTop: 6 }} /> : null}
    {notice ? <Text accessibilityLiveRegion="polite" style={[styles.listMeta, { marginHorizontal: 14, marginTop: 6, color: palette.accent }]}>
      {notice}
    </Text> : null}
    {busy ? <Busy inline label={busy} /> : null}

    {!selectedAgent ? <View style={styles.empty}>
      <Text style={styles.heading}>No active Zots</Text>
      <Text style={styles.emptyText}>Enable Zots on {hostName} in the desktop or macOS app to chat with them here.</Text>
    </View> : tab === 'chat' ? <>
      {messages.length === 0 && !sending ? <Pressable accessible={false} style={styles.empty} onPress={Keyboard.dismiss}>
        <Text style={styles.heading}>{selectedAgent.name}</Text>
        <Text style={styles.emptyText}>
          {selectedAgent.role_description || `Connected to ${selectedAgent.name} on ${hostName}.`}
        </Text>
        <Action
          label={agentGoals.length === 0 ? 'Set up my first ongoing task' : 'Summarize current tasks'}
          quiet
          onPress={() => void sendMessage(
            agentGoals.length === 0
              ? 'Help me set up my first ongoing task'
              : 'Summarize the tasks you are currently tracking',
          )}
        />
      </Pressable> : <ScrollView ref={scroll} style={styles.flex} contentContainerStyle={styles.messages}
        onContentSizeChange={() => { if (follower.following()) scroll.current?.scrollToEnd({ animated: false }); }}
        scrollEventThrottle={64}
        onScroll={({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) =>
          follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height })}
        keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
        {messages.map((msg) => {
          const isUser = msg.role === 'user';
          const isProactive = msg.kind === 'proactive' || msg.kind === 'needs_input' || msg.kind === 'task_update';
          const linkedGoal = msg.goal_id ? agentGoals.find((goal) => goal.id === msg.goal_id) ?? null : null;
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
              {isPendingInput ? <View style={{
                paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999,
                backgroundColor: palette.accentSoft, borderWidth: 1, borderColor: palette.accent,
              }}>
                <Text style={{ fontSize: 11, fontWeight: '700', color: palette.accent }}>Needs your input</Text>
              </View> : null}
              {isResolvedInput ? <View style={{
                paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999,
                backgroundColor: palette.raised, borderWidth: 1, borderColor: palette.line,
              }}>
                <Text style={[styles.listMeta, { fontWeight: '600' }]}>Input resolved</Text>
              </View> : null}
              {isProactive && msg.kind !== 'needs_input' ? <View style={{
                paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999,
                backgroundColor: palette.accentSoft,
              }}>
                <Text style={{ fontSize: 11, fontWeight: '600', color: palette.accent }}>Proactive update</Text>
              </View> : null}
            </View>

            <ToolChips events={msg.tool_events} />

            <View style={[
              styles.card,
              isPendingInput && { borderColor: palette.accent, backgroundColor: palette.accentSoft },
              isResolvedInput && { opacity: 0.78 },
              isProactive && msg.kind !== 'needs_input' && { borderColor: palette.accent },
            ]}>
              <Markdown text={msg.content} />
            </View>

            {isPendingInput && linkedGoal ? <View style={{ gap: 8 }}>
              <View style={styles.row}>
                <Action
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
                <Action
                  label="Resume & Run Now"
                  quiet
                  disabled={!!busy}
                  onPress={() => void mutateGoal(`Resuming ${linkedGoal.title}…`, async () => {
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
                  placeholderTextColor={palette.muted}
                  value={respondingNote}
                  onChangeText={setRespondingNote}
                  keyboardAppearance={palette.dark ? 'dark' : 'light'}
                />
                <Action
                  label="Send"
                  disabled={!respondingNote.trim() || !!busy}
                  onPress={() => void mutateGoal(`Steering ${linkedGoal.title}…`, async () => {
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
        })}

        {sending ? <View style={styles.assistant}>
          <Text style={[styles.label, { color: palette.text }]}>{selectedAgent.name}</Text>
          <ToolChips events={streamTools} />
          {streamed ? <View style={styles.card}><Markdown text={streamed} /></View> : null}
          <Busy inline label={`${selectedAgent.name} is replying…`} />
        </View> : null}
      </ScrollView>}

      <View style={styles.composer}>
        <TextInput
          accessibilityLabel={`Message ${selectedAgent.name}`}
          placeholder={`Message ${selectedAgent.name}`}
          placeholderTextColor={palette.muted}
          style={styles.composeInput}
          keyboardAppearance={palette.dark ? 'dark' : 'light'}
          value={draft}
          onChangeText={setDraft}
          multiline
        />
        {sending ? <Pressable accessibilityRole="button" accessibilityLabel="Stop reply" hitSlop={6} style={styles.send}
          onPress={stopReply}><Text style={styles.sendText}>■</Text></Pressable>
          : <Pressable accessibilityRole="button" accessibilityLabel="Send message" hitSlop={6}
            disabled={!draft.trim()} style={[styles.send, !draft.trim() && styles.disabled]}
            onPress={() => void sendMessage()}><Text style={styles.sendText}>↑</Text></Pressable>}
      </View>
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
            <View style={{
              paddingHorizontal: 8, paddingVertical: 2, borderRadius: 999,
              backgroundColor: needsInput ? palette.accentSoft : palette.raised,
              borderWidth: 1, borderColor: needsInput ? palette.accent : palette.line,
            }}>
              <Text style={{ fontSize: 11, fontWeight: '700', color: needsInput ? palette.accent : palette.muted }}>
                {needsInput ? 'Needs input' : goal.status}
              </Text>
            </View>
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
            <Action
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
            <Action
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
            <Action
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
              placeholderTextColor={palette.muted}
              value={respondingNote}
              onChangeText={setRespondingNote}
              keyboardAppearance={palette.dark ? 'dark' : 'light'}
            />
            <Action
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
            ? `Sending scheduled Zot updates to ${overview.settings.notify_webhook_url}`
            : 'Optional webhook (such as ntfy.sh or Pushover) so scheduled Zot updates can notify your phone even when Brazier is closed.'}
        </Text>
        <Action label={overview?.settings.notify_webhook_url ? 'Edit webhook URL' : 'Set webhook URL'} quiet onPress={() => {
          setWebhookDraft(overview?.settings.notify_webhook_url ?? '');
          setShowSettings(true);
        }} />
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
          onChangeText={setWebhookDraft}
          placeholder="https://ntfy.sh/your-topic"
          placeholderTextColor={palette.muted}
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          keyboardAppearance={palette.dark ? 'dark' : 'light'}
          editable={!savingWebhook}
        />
        <View style={styles.row}>
          <Action
            label={savingWebhook ? 'Saving…' : 'Save'}
            disabled={savingWebhook}
            onPress={() => void saveWebhook(webhookDraft.trim() || null)}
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
  </KeyboardScreen>;
}
