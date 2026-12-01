import { withReconnect } from './reconnect.ts';
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ActivityIndicator, Alert, AppState, Keyboard, Modal, Platform, Pressable, SafeAreaView, ScrollView, Text, TextInput, View,
} from 'react-native';
import {
  chatBranch, chatContext, DaemonError, messageText, reasoningOf, regenerationPoint, toolCallsOf, turnPath, waitingForTurn,
  type Conversation, type Credential, type Message, type Model, type Tool, type ToolCall, type TranscriptMessage,
} from './api.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { Conversations } from './Conversations.tsx';
import type { ChatBackend } from './local/engine.ts';
import { Markdown } from './Markdown.tsx';
import { generatedMediaMessage, mediaByMessage, toolCallMedia } from './media.ts';
import { MediaList } from './Media.tsx';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, dragDismiss, ErrorText, errorText, IconButton, KeyboardScreen, Queued, Sheet, useStyles } from './ui.tsx';

function ToolCalls({ calls }: { calls: readonly ToolCall[] }) {
  const styles = useStyles();
  const [open, setOpen] = useState<string | null>(null);
  return <>{calls.map((call) => <Pressable key={call.call_id} accessibilityRole="button" style={styles.card}
    onPress={() => setOpen(open === call.call_id ? null : call.call_id)}>
    <Text style={call.is_error ? styles.error : styles.listMeta}>
      {call.is_error ? '✕' : '⚙'} {call.name}{call.is_error ? ' failed' : ''}</Text>
    {open === call.call_id ? <>
      <Text selectable style={styles.mono}>{call.arguments}</Text>
      {call.output ? <Text selectable style={styles.mono}>{call.output.slice(0, 4000)}</Text> : null}
    </> : null}
  </Pressable>)}</>;
}

const reasoningMetadata = (reasoning?: string | null) =>
  reasoning?.trim() ? { metadata: { reasoning_content: reasoning.trim() } } : {};

/** A model's reasoning, folded to one line until it is opened. */
function Reasoning({ text, live = false }: { text: string; live?: boolean }) {
  const styles = useStyles();
  const [open, setOpen] = useState(false);
  const trimmed = text.trim();
  if (!trimmed) return null;
  return <Pressable accessibilityRole="button" accessibilityState={{ expanded: open }}
    accessibilityLabel={live ? 'Reasoning, in progress' : 'Reasoning'} style={styles.card} onPress={() => setOpen(!open)}>
    <Text style={styles.listMeta}>{open ? '▾' : '▸'} {live ? 'Reasoning…' : 'Reasoning'}</Text>
    <Text selectable={open} numberOfLines={open ? undefined : 2} style={[styles.listMeta, { fontStyle: 'italic' }]}>
      {open ? trimmed : trimmed.replace(/\s+/g, ' ').slice(live ? -160 : 0)}</Text>
  </Pressable>;
}

/**
 * `backend` is a paired host or this device. With `onOpenModels` set the chat is on this device: its tools
 * run on the phone, and the host-only entry point (Agent) is not shown.
 */
export function Chat({
  backend: api, credential, hostName, modelsRevision = 0, disabledTools, onDisabledTools, onUnauthorized, onOpenSettings,
  onOpenGenerate, onOpenAgent, onOpenModels, location,
}: {
  backend: ChatBackend; credential: Credential | null; hostName: string; modelsRevision?: number;
  disabledTools: readonly string[];
  onDisabledTools: (names: string[]) => void; onUnauthorized: (error: unknown) => void; onOpenSettings: () => void;
  onOpenGenerate: () => void; onOpenAgent: () => void; onOpenModels?: () => void;
  /** The conversation title with the switch for where inference runs under it. */
  location?: (title: string, busy: boolean) => ReactNode;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const local = !!onOpenModels;
  const [models, setModels] = useState<Model[]>([]);
  const [model, setModel] = useState('');
  const [showModels, setShowModels] = useState(false);
  const [conversations, setConversations] = useState<Conversation[]>([]);
  const [selected, setSelected] = useState<Conversation | null>(null);
  const [messages, setMessages] = useState<Message[]>([]);
  const [showDrawer, setShowDrawer] = useState(false);
  const [draft, setDraft] = useState('');
  const [streamed, setStreamed] = useState('');
  const [thinking, setThinking] = useState('');
  const [tools, setTools] = useState<Tool[]>([]);
  const [showTools, setShowTools] = useState(false);
  const [running, setRunning] = useState<ToolCall[]>([]);
  // On this device only some runtimes can call tools; a host decides for itself.
  const [toolsUsable, setToolsUsable] = useState(true);
  const [status, setStatus] = useState('');
  const offeredTools = toolsUsable ? tools : [];
  const enabledTools = offeredTools.filter(({ name }) => !disabledTools.includes(name));
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  // While the host is being asked whether it is still writing a reply, a conversation is not yet called unanswered.
  const [checking, setChecking] = useState(false);
  const currentTurn = useRef<AbortController | null>(null);
  // Messages sent while something else is running; they go out in order, one turn each.
  const [queued, setQueued] = useState<string[]>([]);
  const queue = useRef<string[]>([]);
  const setQueue = (next: string[]) => { queue.current = next; setQueued(next); };
  /** Puts `first` and everything queued back in the composer, ahead of what is typed there. */
  const unsend = (first: string[] = []) => {
    const unsent = [...first, ...queue.current];
    setQueue([]);
    if (unsent.length) setDraft((current) => [...unsent, current].filter(Boolean).join('\n\n'));
  };
  // The conversation whose reply the host is writing and will save itself, with or without this app.
  const hostTurn = useRef<Conversation | null>(null);
  const mounted = useRef(true);
  const detached = useRef(false);
  const suspended = useRef(false);
  const shownChat = useRef<Conversation | null>(null);
  shownChat.current = selected;
  const scroll = useRef<ScrollView>(null);
  const afterDismiss = useRef<(() => void) | null>(null);
  // On iOS a modal whose screen is hidden while it is still closing never finishes, and no modal opens after it.
  const leave = (open: () => void) => {
    setShowDrawer(false); setShowModels(false);
    if (Platform.OS === 'ios') afterDismiss.current = open; else open();
  };
  const dismissed = () => { const open = afterDismiss.current; afterDismiss.current = null; open?.(); };
  const generating = busy === 'Generating…';

  function report(cause: unknown) {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    else setError(errorText(cause));
  }

  async function refresh() {
    setBusy('Refreshing…');
    setError('');
    try {
      // A host too old to list tools still chats; it just offers none.
      const [available, history, offered] = await Promise.all([
        api.models(), api.conversations(), api.tools().catch((cause) => {
          if (cause instanceof DaemonError && cause.status === 401) throw cause;
          return [];
        }),
      ]);
      setTools(offered);
      setModels(available);
      setConversations(history);
      if (selected && !history.some(({ id }) => id === selected.id)) {
        setSelected(null);
        setMessages([]);
      }
      if (model && !available.some(({ id }) => id === model)) setModel('');
    } catch (cause) {
      report(cause);
    } finally {
      setBusy('');
    }
  }

  useEffect(() => {
    void refresh();
    return () => { mounted.current = false; currentTurn.current?.abort(); };
  }, []);

  /**
   * Waits for the reply the host is writing for `chat` and shows what it saved. False when the host is not
   * writing one and has nothing new.
   */
  async function follow(chat: Conversation, known: number): Promise<boolean> {
    if (!api.turnActive) return false;
    // Asked again when the host cannot be reached: this is often called just as the connection broke.
    setChecking(true);
    let active = await withReconnect({
      attempt: () => api.turnActive!(chat.id),
      transient: (cause) => !(cause instanceof DaemonError) || cause.status === undefined,
      wanted: () => mounted.current && shownChat.current?.id === chat.id,
    }).finally(() => setChecking(false));
    if (active) {
      hostTurn.current = chat;
      setBusy('Generating…');
      setStatus('Still writing on the host…');
    }
    // The turn may be waiting behind another user's request rather than being written.
    const queue = !active || !api.queue ? undefined : setInterval(() => {
      void api.queue!().then((state) => {
        if (hostTurn.current?.id !== chat.id) return;
        setStatus(state?.waiting_for_other_user ? waitingForTurn(hostName) : 'Still writing on the host…');
      }, () => undefined);
    }, 3_000);
    try {
      // A wait that fails is asked again: the network is often not back the moment the app is.
      for (let failures = 0; active && mounted.current && shownChat.current?.id === chat.id;) {
        try {
          active = await api.turnActive(chat.id, 20);
          failures = 0;
        } catch (cause) {
          if ((cause instanceof DaemonError && cause.status !== undefined) || (failures += 1) > 20) throw cause;
          await new Promise((resolve) => setTimeout(resolve, 1500));
        }
      }
      if (!mounted.current || shownChat.current?.id !== chat.id) return true;
      const saved = chatBranch(await api.messages(chat.id));
      setMessages(saved);
      return saved.length > known;
    } finally {
      clearInterval(queue);
      if (hostTurn.current?.id === chat.id) {
        hostTurn.current = null;
        setStatus('');
        setBusy((current) => current === 'Generating…' ? '' : current);
      }
    }
  }

  // The system closes the connection of an app it suspends; the host carries on and saves the reply. Ask for
  // a notice when it is done, and catch up on return.
  const resume = useRef<() => void>(() => undefined);
  resume.current = () => {
    cancelCompletionNotice();
    // A stream open when the app was suspended is usually dead without saying so: wait for the saved reply instead.
    // A host too old to save replies is left alone: its stream is the only copy.
    const turn = currentTurn.current;
    const chat = hostTurn.current;
    if (chat && turn) {
      void api.turnState?.(chat.id).then((state) => {
        if (state === 'unsupported' || currentTurn.current !== turn) return;
        detached.current = true;
        turn.abort();
      }, () => undefined);
      return;
    }
    if (local || !selected || busy || currentTurn.current) return;
    void follow(selected, messages.length).catch(() => undefined);
  };
  useEffect(() => {
    const listener = AppState.addEventListener('change', (state) => {
      if (state === 'active') {
        if (suspended.current) resume.current();
        suspended.current = false;
      } else if (state !== 'background') return;
      else suspended.current = true;
      if (state === 'background' && hostTurn.current && credential) {
        noticeWhenDone({ url: credential.origin + turnPath(hostTurn.current.id, 3600), apiKey: credential.apiKey },
          'Reply ready', hostTurn.current.title || 'Your chat has a new reply.');
      }
    });
    return () => listener.remove();
  }, [credential]);

  function stop() {
    unsend();
    const chat = hostTurn.current;
    if (chat) void api.cancelTurn?.(chat.id).catch(() => undefined);
    currentTurn.current?.abort();
  }

  // The list is read again each time the drawer opens: the last conversation written to moves to the top, and a
  // host's list also changes from its desktop app and other phones.
  useEffect(() => {
    if (showDrawer) void api.conversations().then(setConversations, () => undefined);
  }, [showDrawer]);

  // Models added or deleted on the Models screen while this chat stays mounted behind it. Opening the
  // picker also rereads the list: a system model can become available while the app is running.
  useEffect(() => {
    if (!modelsRevision && !(local && showModels)) return;
    void api.models().then((available) => {
      setModels(available);
      setModel((current) => available.some(({ id }) => id === current) ? current : '');
    }).catch(report);
  }, [modelsRevision, local && showModels]);

  useEffect(() => {
    let current = true;
    if (!api.supportsTools || !model) setToolsUsable(!api.supportsTools);
    else void api.supportsTools(model).then((usable) => { if (current) setToolsUsable(usable); }, () => undefined);
    return () => { current = false; };
  }, [model]);

  async function chooseModel(id: string) {
    // Asked while the picker is still open: iOS drops an alert raised while a sheet is closing.
    const warning = await api.loadWarning?.(id).catch(() => null);
    if (warning && !await new Promise<boolean>((resolve) => Alert.alert('Load this model?',
      `${warning}. Loading it may close the app.`, [
        { text: 'Cancel', style: 'cancel', onPress: () => resolve(false) },
        { text: 'Load anyway', onPress: () => resolve(true) },
      ], { cancelable: true, onDismiss: () => resolve(false) }))) return;
    setShowModels(false);
    setBusy('Preparing chat model…');
    setError('');
    try {
      await api.prepare(id, undefined, (waiting) =>
        setBusy((current) => current && (waiting ? waitingForTurn(hostName) : 'Preparing chat model…')));
      setModel(id);
    } catch (cause) {
      report(cause);
    } finally {
      setBusy('');
    }
  }

  async function openConversation(conversation: Conversation) {
    // Queued messages were written for the chat being left: they are not sent to another one.
    unsend();
    setShowDrawer(false);
    setBusy('Loading conversation…');
    setError('');
    try {
      const saved = chatBranch(await api.messages(conversation.id));
      setMessages(saved);
      setSelected(conversation);
      shownChat.current = conversation;
      setBusy('');
      // A reply started before the app was closed, or from another device, may still be on its way.
      if (!local) await follow(conversation, saved.length);
    } catch (cause) {
      report(cause);
    } finally {
      setBusy((current) => current === 'Loading conversation…' ? '' : current);
    }
  }

  function newChat() {
    setQueue([]); setSelected(null); setMessages([]); setDraft(''); setError(''); setShowDrawer(false);
  }

  function submit() {
    const prompt = draft.trim();
    if (!prompt) return;
    setDraft('');
    if (busy || currentTurn.current || !model) return setQueue([...queue.current, prompt]);
    Keyboard.dismiss();
    void send(prompt);
  }

  useEffect(() => {
    if (busy || currentTurn.current || !model || !queued.length) return;
    setQueue(queued.slice(1));
    void send(queued[0]);
  }, [busy, model, queued]);

  /**
   * Sends `prompt`. Null answers the message already at the end of the conversation, which was sent but never
   * replied to; with `again` the shown reply is written anew from the message it answered.
   */
  async function send(prompt: string | null, again?: { user: Message; history: Message[] }) {
    if (!model || busy || currentTurn.current) return;
    if (prompt === null && (!selected || messages.at(-1)?.role !== 'user')) return;
    const turn = new AbortController();
    currentTurn.current = turn;
    setBusy('Generating…');
    setError('');
    let stored = !!again;
    let failed = false;
    // Once the reply is complete, Stop no longer discards it: it is being saved.
    let answered = false;
    let opened = selected;
    let known = messages.length;
    const shown = messages;
    try {
      const chat = opened = selected ?? await api.createConversation(prompt!);
      if (!selected) {
        setSelected(chat);
        shownChat.current = chat;
        setConversations((previous) => [chat, ...previous]);
      }
      if (turn.signal.aborted) return;
      // The reply may have been saved, or still be on its way, without this app having heard: a second answer
      // would put the first on a branch nobody sees.
      if (prompt === null && !local && await follow(chat, messages.length)) { answered = true; return; }
      const { user, history } = again ?? (prompt === null ? { user: messages.at(-1)!, history: messages }
        : await api.appendUserMessage(chat.id, selected ? messages : [], prompt));
      stored = true;
      setMessages(history);
      known = history.length;
      if (turn.signal.aborted) return;
      // Named for its conversation, the reply is saved by the host even if this app is closed meanwhile.
      const saving = !local && api.turnActive ? { conversation: chat.id, parent: user.id } : undefined;
      if (saving) { hostTurn.current = chat; allowCompletionNotice(); }
      let hostSaved: Message[] | null = null;
      const transcript: TranscriptMessage[] = [];
      const calls: ToolCall[] = [];
      // What the model reasoned since its last tool round; saved with the message it led to.
      let thought = '';
      const remembered = await api.recall?.(prompt ?? messageText(user.content)).catch(() => null);
      if (turn.signal.aborted) return;
      // Sent with this turn only: memories are the host's to keep, not part of the conversation.
      const context = [...(remembered ? [{ role: 'system', content: remembered }] : []), ...chatContext(history)];
      const answer = await api.chat(model, context, turn.signal, {
        onToken: (token) => { setStatus(''); setStreamed((text) => text + token); },
        onReasoning: (text) => { thought += text; setStatus(''); setThinking(thought); },
        onToolCall: (call) => { calls.push(call); setRunning([...calls]); setStatus(''); },
        onStatus: (text, queued) => setStatus(queued ? waitingForTurn(hostName) : text),
        onSaved: (stored) => { hostSaved = stored; },
        onTranscript: (message) => {
          if (message.role === 'assistant') {
            transcript.push({ ...message, reasoning_content: message.reasoning_content || thought });
            thought = '';
            setThinking('');
            setStreamed('');
            // A device runs the calls itself, one after another; a host names its calls as they stream.
            if (local) setStatus(`Calling ${toolCallsOf([{ ...message, id: '', parent_id: null }]).get('')
              ?.map(({ name }) => name).join(', ') ?? 'a tool'}…`);
          } else transcript.push(message);
        },
      }, enabledTools.map(({ name }) => name), saving);
      if (hostSaved) {
        answered = true;
        setMessages([...history, ...hostSaved as Message[]]);
        return;
      }
      if (turn.signal.aborted) return;
      answered = true;
      let parent = user.id;
      const saved = [...history];
      for (const entry of transcript) {
        const step = await api.createMessage(chat.id, {
          parent_id: parent, role: entry.role, content: entry.content ?? '',
          tool_calls: entry.tool_calls ?? null, tool_call_id: entry.tool_call_id ?? null,
          ...(entry.role === 'assistant' ? { model, ...reasoningMetadata(entry.reasoning_content) } : {}),
        });
        saved.push(step);
        parent = step.id;
      }
      if (answer.trim()) {
        saved.push(await api.createMessage(chat.id, { parent_id: parent, role: 'assistant', content: answer, model, ...reasoningMetadata(thought) }));
      }
      const generated = generatedMediaMessage(calls);
      if (generated) saved.push(await api.createMessage(chat.id, { parent_id: saved.at(-1)!.id, ...generated, model }));
      setMessages(saved);
    } catch (cause) {
      // A stream that broke is not a reply that failed: the host may still be writing it, or have saved it.
      const lost = hostTurn.current && opened && !answered && (detached.current || !turn.signal.aborted) &&
        (detached.current || !(cause instanceof DaemonError) || cause.status === undefined || cause.status === 409);
      if (lost) {
        currentTurn.current = null;
        setStreamed(''); setRunning([]);
        if (await follow(opened!, known).catch(() => false)) { answered = true; return; }
      }
      if (answered || !turn.signal.aborted) { failed = true; report(cause); }
    } finally {
      if (hostTurn.current?.id === opened?.id) hostTurn.current = null;
      detached.current = false;
      const stopped = turn.signal.aborted && !answered;
      // A turn that failed or was stopped does not carry on with the queue: what was not sent goes back to the composer.
      if (!stored || failed || stopped) unsend(stored || prompt === null ? [] : [prompt]);
      if (stopped) setError('Generation stopped. Unfinished replies are not saved.');
      // The reply being replaced is still saved: show it again when no new one took its place.
      if (again && (failed || stopped) && shownChat.current?.id === opened?.id) setMessages(shown);
      currentTurn.current = null;
      setStreamed('');
      setThinking('');
      setRunning([]);
      setStatus('');
      setBusy('');
    }
  }

  // A reply that never arrived (the app was closed, the turn failed or was stopped) leaves the conversation ending
  // in the user's message. Answering it again must not send that message twice.
  const unanswered = !!selected && !busy && !checking && !queued.length && messages.at(-1)?.role === 'user';
  const modelName = (id: string) => models.find((entry) => entry.id === id)?.name ?? id;
  const visible = messages.filter(({ role }) => role === 'user' || role === 'assistant');
  const redo = useMemo(() => model && selected ? regenerationPoint(messages) : null, [model, selected, messages]);
  const savedCalls = useMemo(() => toolCallsOf(messages), [messages]);
  const savedMedia = useMemo(() => mediaByMessage(messages), [messages]);
  const toggleTool = (name: string) => onDisabledTools(disabledTools.includes(name)
    ? disabledTools.filter((other) => other !== name) : [...disabledTools, name]);
  const groupOf = (tool: Tool) => tool.server_name ?? (local ? 'On this device' : 'Built in');
  const toolGroups = [...new Set(offeredTools.map(groupOf))];

  return <KeyboardScreen>
    <View style={styles.topBar}>
      <IconButton glyph="☰" label="Conversations" onPress={() => { Keyboard.dismiss(); setShowDrawer(true); }} />
      {location?.(selected?.title ?? 'New chat', !!busy)
        ?? <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>{selected?.title ?? 'New chat'}</Text>}
      <Pressable accessibilityRole="button" accessibilityLabel="Choose model" disabled={!!busy}
        hitSlop={6} style={[styles.chip, !!busy && styles.disabled]} onPress={() => setShowModels(true)}>
        <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{modelName(model) || 'Choose model'} ▾</Text>
      </Pressable>
      <IconButton glyph="＋" label="New chat" disabled={!!busy} onPress={newChat} />
    </View>
    {error ? <ErrorText message={error} style={{ margin: 10 }} /> : null}
    {visible.length === 0 && !streamed && !thinking && !running.length && !queued.length ? <Pressable accessible={false} style={styles.empty} onPress={Keyboard.dismiss}>
      <Text style={styles.brand}>Brazier</Text>
      <Text style={styles.emptyText}>{model ? (local ? 'Replies are generated on this device.' : `Connected to ${hostName}.`)
        : local && !models.length && !busy ? 'Add a model to chat on this device.' : 'Choose a chat model to start.'}</Text>
      {!model && !busy ? (local && !models.length
        ? <Action label="Add a model" onPress={onOpenModels!} />
        : <Action label="Choose model" onPress={() => setShowModels(true)} />) : null}
    </Pressable> : <ScrollView style={styles.flex} contentContainerStyle={styles.messages} ref={scroll}
      onContentSizeChange={() => scroll.current?.scrollToEnd({ animated: false })} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {visible.map((message) => {
        const calls = savedCalls.get(message.id);
        const media = savedMedia.media.get(message.id);
        if (!media && savedMedia.moved.has(message.id)) return null;
        const text = messageText(message.content) || (calls || media || reasoningOf(message) ? '' : 'Non-text message');
        if (message.role === 'user') {
          return <View key={message.id} style={{ gap: 6 }}>
            {text ? <View style={styles.userBubble}><Text selectable style={styles.body}>{text}</Text></View> : null}
            {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
          </View>;
        }
        return <View key={message.id} style={styles.assistant}>
          <Reasoning text={reasoningOf(message)} />
          {text ? <Markdown text={text} /> : null}
          {calls ? <ToolCalls calls={calls} /> : null}
          {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
        </View>;
      })}
      {running.length ? <View style={styles.assistant}>
        <ToolCalls calls={running} />
        {credential ? <MediaList credential={credential} blobs={toolCallMedia(running)} /> : null}
      </View> : null}
      {thinking || streamed ? <View style={styles.assistant}>
        <Reasoning live={!streamed} text={thinking} />
        {streamed ? <Markdown text={streamed} /> : null}
      </View> : null}
      {redo && !busy && !queued.length ? <Pressable accessibilityRole="button" accessibilityLabel="Regenerate reply"
        hitSlop={6} style={{ alignSelf: 'flex-start' }} onPress={() => void send(messageText(redo.user.content), redo)}>
        <Text style={styles.listMeta}>↻ Regenerate</Text>
      </Pressable> : null}
      {unanswered ? <View style={{ gap: 6, alignItems: 'flex-start' }}>
        <Text style={styles.listMeta}>This message has no reply.</Text>
        <Action label="Retry" quiet disabled={!model} onPress={() => void send(null)} />
      </View> : null}
      <Queued messages={queued} onRemove={(index) => setQueue(queued.filter((_, at) => at !== index))} />
    </ScrollView>}
    {busy ? <Busy inline label={generating && status ? status : busy} /> : null}
    <View style={styles.composer}>
      {offeredTools.length ? <IconButton glyph={enabledTools.length ? '⚙' : '⊘'}
        label={`Tools, ${enabledTools.length} of ${offeredTools.length} on`} onPress={() => setShowTools(true)} /> : null}
      <TextInput accessibilityLabel="Message" placeholder={local ? 'Message a model on this device' : `Message ${hostName}`} placeholderTextColor={palette.muted}
        style={styles.composeInput} keyboardAppearance={palette.dark ? 'dark' : 'light'} value={draft} onChangeText={setDraft} multiline />
      {generating ? <Pressable accessibilityRole="button" accessibilityLabel="Stop" hitSlop={6} style={styles.send}
        onPress={stop}><Text style={styles.sendText}>■</Text></Pressable> : null}
      {!generating || draft.trim() ? <Pressable accessibilityRole="button" accessibilityLabel={busy ? 'Queue message' : 'Send'} hitSlop={6}
        disabled={!draft.trim() || (!model && !busy)} style={[styles.send, (!draft.trim() || (!model && !busy)) && styles.disabled]}
        onPress={submit}><Text style={styles.sendText}>↑</Text></Pressable> : null}
    </View>

    <Sheet title="Chat models" visible={showModels} onClose={() => setShowModels(false)} onDismiss={dismissed}>
      <ScrollView>
        {models.length === 0 ? <Text style={[styles.emptyText, { padding: 18 }]}>
          {local ? 'No models on this device yet.' : 'No chat models on this host. Add one on the host, then refresh.'}</Text> : null}
        {models.map(({ id }) => <Pressable key={id} accessibilityRole="button" accessibilityState={{ selected: id === model }}
          style={[styles.listItem, id === model && styles.listItemOn]} onPress={() => void chooseModel(id)}>
          <Text style={styles.check}>{id === model ? '✓' : ''}</Text>
          <Text style={styles.listText}>{modelName(id)}</Text>
        </Pressable>)}
        <View style={{ padding: 18 }}>{local
          ? <Action label="Manage models" quiet onPress={() => leave(onOpenModels!)} />
          : <Action label="Refresh" quiet disabled={!!busy} onPress={() => void refresh()} />}</View>
      </ScrollView>
    </Sheet>

    <Sheet title={`Tools · ${enabledTools.length} of ${offeredTools.length} on`} visible={showTools} onClose={() => setShowTools(false)}>
      <ScrollView>
        {local ? <Text style={[styles.listMeta, { paddingHorizontal: 18, paddingBottom: 8 }]}>
          These run on this phone. Tools marked 🌐 send the search or the address to the web when the model uses them.</Text> : null}
        <View style={[styles.row, { paddingHorizontal: 18, paddingBottom: 8 }]}>
          <Action label="All" quiet onPress={() => onDisabledTools([])} />
          <Action label="None" quiet onPress={() => onDisabledTools(offeredTools.map(({ name }) => name))} />
        </View>
        {toolGroups.map((group) => <View key={group}>
          <Text style={[styles.section, { paddingHorizontal: 18 }]}>{group}</Text>
          {offeredTools.filter((tool) => groupOf(tool) === group).map((tool) => {
            const on = !disabledTools.includes(tool.name);
            return <Pressable key={tool.name} accessibilityRole="switch" accessibilityState={{ checked: on }}
              style={styles.listItem} onPress={() => toggleTool(tool.name)}>
              <Text style={styles.check}>{on ? '✓' : ''}</Text>
              <View style={styles.flex}>
                <Text style={styles.listText}>{tool.title || tool.name}{tool.network ? '  🌐' : ''}</Text>
                {tool.description ? <Text numberOfLines={2} style={styles.listMeta}>{tool.description}</Text> : null}
              </View>
            </Pressable>;
          })}
        </View>)}
      </ScrollView>
    </Sheet>

    <Modal transparent visible={showDrawer} animationType="fade" onRequestClose={() => setShowDrawer(false)} onDismiss={dismissed}>
      <View style={styles.backdrop}>
        <SafeAreaView style={styles.drawer}>
          <View style={styles.header}>
            <Text style={styles.brand}>Brazier</Text>
            <Text numberOfLines={1} style={styles.subtitle}>{hostName}</Text>
          </View>
          <View style={{ paddingHorizontal: 18 }}><Action label="New chat" disabled={!!busy} onPress={newChat} /></View>
          <Text style={[styles.section, { paddingHorizontal: 18 }]}>Conversations</Text>
          <Conversations api={api} conversations={conversations} selectedId={selected?.id} disabled={!!busy}
            loading={busy === 'Refreshing…'} onOpen={(chat) => void openConversation(chat)}
            onRenamed={(chat) => {
              setConversations((current) => current.map((entry) => entry.id === chat.id ? chat : entry));
              setSelected((current) => current?.id === chat.id ? chat : current);
            }}
            onDeleted={(id) => {
              setConversations((current) => current.filter((entry) => entry.id !== id));
              if (selected?.id === id) { setSelected(null); setMessages([]); }
            }}
            onUnauthorized={(cause) => {
              if (!(cause instanceof DaemonError && cause.status === 401)) return false;
              onUnauthorized(cause);
              return true;
            }} />
          {local ? <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => leave(onOpenModels!)}>
            <Text style={styles.iconText}>▤</Text><Text style={styles.listText}>Models</Text>
          </Pressable> : null}
          <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => leave(onOpenGenerate)}>
            <Text style={styles.iconText}>✦</Text><Text style={styles.listText}>Generate</Text>
          </Pressable>
          {local ? null : <>
            <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => leave(onOpenAgent)}>
              <Text style={styles.iconText}>🛠</Text><Text style={styles.listText}>Agent</Text>
            </Pressable>
          </>}
          <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => leave(onOpenSettings)}>
            <Text style={styles.iconText}>⚙</Text><Text style={styles.listText}>Settings</Text>
          </Pressable>
        </SafeAreaView>
        <Pressable style={styles.flex} accessibilityLabel="Close conversations" onPress={() => setShowDrawer(false)} />
      </View>
    </Modal>
  </KeyboardScreen>;
}
