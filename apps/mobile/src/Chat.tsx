import { turnReasoning } from './turnReasoning.ts';
import { ArrowUp, AudioLines, Bot, ChevronDown, ChevronLeft, ChevronRight, CircleOff, CircleX, FileText, Film, Globe, Images, Library, MessagesSquare, Mic, Orbit, PanelLeft, Paperclip, Pencil, RotateCw, Settings2, SlidersHorizontal, Sparkles, Square, SquarePen, Wrench, X, type LucideIcon } from 'lucide-react-native';
import { friendlyName } from './hostModels.ts';
import { offerVoice } from './voice.ts';
import { HostPreferences } from './HostPreferences.tsx';
import { VoiceSheet, VoiceButton, type VoiceHost } from './Voice.tsx';
import { withReconnect } from './reconnect.ts';
import { createBottomFollower } from './bottomFollower.ts';
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ActivityIndicator, Alert, AppState, Keyboard, Modal, Platform, Pressable, SafeAreaView, ScrollView, Text, View,
} from 'react-native';
import {
  generationLabel, attachmentsOf, branchPoints, branchSiblings, chatBranch, chatContext, DaemonError, interruptsRunningWork, latestBranchTip, messageText, reasoningOf,
  regenerationPoint, toolCallsOf, turnPath, userContent, viewedBranch, waitingForTurn,
  type Attachment, type AttachmentSupport, type Conversation, type Credential, type Message, type Model, type Tool, type ToolCall,
  type TranscriptMessage,
} from './api.ts';
import { acceptAttachments } from './attachments.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { AgentWorkspaceSheet } from './AgentWorkspace.tsx';
import { WEB_TOOLS, type AgentWorkspace } from './local/agent.ts';
import { Conversations } from './Conversations.tsx';
import type { ChatBackend } from './local/engine.ts';
import type { NewMessage } from './local/conversations.ts';
import { extractText } from './local/documents.ts';
import { Markdown } from './Markdown.tsx';
import { generatedMediaMessage, mediaByMessage, toolCallMedia } from './media.ts';
import { forgetBlobFile } from './blobFiles.ts';
import { MediaList } from './Media.tsx';
import { pickFiles, pickLibraryMedia, type PickedFile } from './photos.ts';
import { useTheme } from './theme.ts';
import { DrawerHeader, DrawerLink, SelectionMark, Glyph, Action, barTextScale, Busy, dragDismiss, ErrorText, errorText, IconButton, Reasoning, ToolBar, KeyboardScreen, Queued, Sheet, TextInput, useStyles } from './ui.tsx';

// Only retry reads. Repeating a write after a lost response could submit the same turn twice.
const retryHostRead = (cause: unknown) => !(cause instanceof DaemonError) ||
  cause.status === undefined || cause.status === 408 || cause.status === 429 || cause.status >= 500;

// Keep one expandable list for all rounds of a reply.
function groupCalls(messages: readonly Message[], calls: Map<string, ToolCall[]>) {
  const groups = new Map<string, ToolCall[]>();
  let group: ToolCall[] | undefined;
  for (const message of messages) {
    if (message.role === 'user') group = undefined;
    const round = calls.get(message.id);
    if (!round?.length) continue;
    if (!group) groups.set(message.id, group = []);
    else groups.set(message.id, []);
    group.push(...round);
  }
  return groups;
}

function ToolCalls({ calls }: { calls: readonly ToolCall[] }) {
  const styles = useStyles();
  const [open, setOpen] = useState<number | null>(null);
  const latest = calls.find(call => call.pending) ?? calls.at(-1);
  if (!latest) return null;
  return <ToolBar label={latest.name + (latest.pending ? '…' : latest.is_error ? ' failed' : '')} count={calls.length}>{calls.map((call, index) => <Pressable key={index} accessibilityState={{ expanded: open === index }} accessibilityRole="button" style={styles.card}
    onPress={() => setOpen(open === index ? null : index)}>
    <View style={styles.inline}>
      <Glyph icon={call.is_error ? CircleX : Wrench} size={15} />
      <Text style={call.is_error ? styles.error : styles.listMeta}>{call.name}{call.is_error ? ' failed' : ''}</Text>
    </View>
    {open === index ? <>
      <Text selectable style={styles.mono}>{call.arguments}</Text>
      {call.output ? <Text selectable style={styles.mono}>{call.output}</Text> : null}
    </> : null}
  </Pressable>)}</ToolBar>;
}

const reasoningMetadata = (reasoning?: string | null) =>
  reasoning?.trim() ? { metadata: { reasoning_content: reasoning.trim() } } : {};

/** A message waiting to be sent, with the files attached to it. */
type Outgoing = { text: string; attachments: Attachment[] };
const attachmentIcon = (type: string) =>
  type.startsWith('image/') ? Images : type.startsWith('audio/') ? AudioLines : type.startsWith('video/') ? Film : FileText;

const outgoingLabel = ({ text, attachments }: Outgoing) =>
  [text, attachments.map(({ name }) => name).join(', ')].filter(Boolean).join('\n');

/** An incognito chat is kept in this screen's memory only: no conversation is made for it, here or on a host. */
const INCOGNITO: Conversation = { id: 'incognito', title: 'Incognito chat' };
const noAttachments: AttachmentSupport = { image: false, audio: false, video: false };

/** Steps through the alternatives to a message: other replies to the same message, or other edits of it. */
function BranchSwitch({ messages, id, disabled, onSelect }: {
  messages: readonly Message[]; id: string; disabled: boolean; onSelect: (id: string) => void;
}) {
  const styles = useStyles();
  const siblings = branchSiblings(messages, id);
  const index = siblings.findIndex((message) => message.id === id);
  if (siblings.length < 2 || index < 0) return null;
  const step = (Icon: LucideIcon, label: string, to: number) => {
    const off = disabled || to < 0 || to >= siblings.length;
    return <Pressable accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ disabled: off }} disabled={off}
      hitSlop={10} style={[{ paddingHorizontal: 6 }, off && styles.disabled]} onPress={() => onSelect(siblings[to].id)}>
      <Glyph icon={Icon} size={16} />
    </Pressable>;
  };
  return <View accessibilityLabel={`Branch ${index + 1} of ${siblings.length}`} style={{ flexDirection: 'row', alignItems: 'center', gap: 4 }}>
    {step(ChevronLeft, 'Previous branch', index - 1)}
    <Text style={styles.listMeta}>{index + 1}/{siblings.length}</Text>
    {step(ChevronRight, 'Next branch', index + 1)}
  </View>;
}

/**
 * `backend` is a paired host or this device. With `onOpenModels` set the chat is on this device: its tools
 * run on the phone. A device agent has an isolated workspace for each task.
 */
export function Chat({
  hiddenModes = [], titles, voiceHost, backend: api, onModel, workspace, credential, hostName, modelsRevision = 0, disabledTools, onDisabledTools, onUnauthorized, onOpenSettings,
  onOpenGenerate, onOpenAgent, onOpenZots, zotUnreadCount = 0, requestedConversation = null, onOpenModels, location,
}: {
  hiddenModes?: string[];
  titles?: 'always' | 'fast' | 'never';
  voiceHost?: VoiceHost;
  backend: ChatBackend; onModel?: (id: string) => void; workspace?: AgentWorkspace; credential: Credential | null; hostName: string; modelsRevision?: number;
  disabledTools: readonly string[];
  onDisabledTools: (names: string[]) => void; onUnauthorized: (error: unknown) => void; onOpenSettings: () => void;
  onOpenGenerate: () => void; onOpenAgent: () => void; onOpenZots?: () => void; zotUnreadCount?: number;
  requestedConversation?: { id: string; nonce: number } | null;
  onOpenModels?: () => void;
  /** The conversation title with the switch for where inference runs under it. */
  location?: (title: string, busy: boolean) => ReactNode;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const local = !!onOpenModels;
  const [showWorkspace, setShowWorkspace] = useState(false);
  const resetWeb = () => {
    if (workspace) onDisabledTools([...new Set([...disabledTools, ...WEB_TOOLS])]);
  };
  const [models, setModels] = useState<Model[]>([]);
  const [model, setModel] = useState('');
  useEffect(() => { onModel?.(model); }, [model, onModel]);
  const [selected, setSelected] = useState<Conversation | null>(null);
  const [hostDefault, setDefault] = useState('');
  const management = voiceHost?.manage ? voiceHost.client : undefined;
  useEffect(() => {
    if (!management) return;
    let active = true;
    void management.runtimeSettings().then(settings => {
      if (active) setDefault(typeof settings.default_chat_model === 'string' ? settings.default_chat_model : '');
    }, () => {});
    return () => { active = false; };
  }, [management, modelsRevision]);
  useEffect(() => {
    if (hostDefault && !selected && models.some(item => item.id === hostDefault)) setModel(current => current || hostDefault);
  }, [hostDefault, models, selected]);
  const [showModels, setShowModels] = useState(false);
  const [conversations, setConversations] = useState<Conversation[]>([]);
  // The branch on screen, and every message known of the conversation: the other branches are found in it.
  const [stats, setStats] = useState<{ user: string; label: string }>();
  const [messages, setMessages] = useState<Message[]>([]);
  const [tree, setTree] = useState<Message[]>([]);
  const shown = useRef<Message[]>([]);
  /** Shows `branch`. With `all`, the conversation as it was just read; otherwise the branch is added to what is known. */
  const show = (branch: Message[], all?: Message[]) => {
    shown.current = branch;
    setMessages(branch);
    setTree((known) => {
      if (all) return all;
      const ids = new Set(known.map(({ id }) => id));
      const added = branch.filter(({ id }) => !ids.has(id));
      return added.length ? [...known, ...added] : known;
    });
  };
  const incognito = selected?.id === INCOGNITO.id;
  const ephemeral = useRef(0);
  // Files sent with the next message. They are on the host as soon as they are chosen.
  const [attachments, setAttachments] = useState<Attachment[]>([]);
  const [support, setSupport] = useState(noAttachments);
  // Files sent to the host for the incognito chat, and whether that put them there. They go when the chat is discarded.
  const privateFiles = useRef(new Map<string, boolean>());
  // Counts incognito chats thrown away, so a file still on its way to the host knows its chat is gone.
  const privateChat = useRef(0);
  const forgetPrivateFiles = () => {
    for (const [sha256, created] of privateFiles.current) {
      if (created) void api.deleteAttachment?.(sha256).catch(() => undefined);
      // The copy this phone kept to show the file goes too.
      if (credential) forgetBlobFile(credential, sha256);
    }
    privateFiles.current.clear();
    privateChat.current += 1;
  };
  const [showAttach, setShowAttach] = useState(false);
  const [attaching, setAttaching] = useState('');
  // While a sent message is being edited the conversation is shown up to it. Cancel goes back to the branch
  // shown `before`, and to what was in the composer.
  const [editing, setEditing] = useState<{ before: Message[]; draft: string; attachments: Attachment[] } | null>(null);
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
  const followVersion = useRef(0);
  const [checking, setChecking] = useState(false);
  const currentTurn = useRef<AbortController | null>(null);
  // Messages sent while something else is running; they go out in order, one turn each.
  const [queued, setQueued] = useState<Outgoing[]>([]);
  const queue = useRef<Outgoing[]>([]);
  const setQueue = (next: Outgoing[]) => { queue.current = next; setQueued(next); };
  /** Puts `first` and everything queued back in the composer, ahead of what is typed and attached there. */
  const unsend = (first: Outgoing[] = []) => {
    const unsent = [...first, ...queue.current];
    setQueue([]);
    if (!unsent.length) return;
    setDraft((current) => [...unsent.map(({ text }) => text), current].filter(Boolean).join('\n\n'));
    setAttachments((current) => [...unsent.flatMap((entry) => entry.attachments), ...current]);
  };
  // The conversation whose reply the host is writing and will save itself, with or without this app.
  const hostTurn = useRef<Conversation | null>(null);
  const watchedJob = useRef<string | null>(null);
  const mounted = useRef(true);
  const detached = useRef(false);
  const suspended = useRef(false);
  const shownChat = useRef<Conversation | null>(null);
  shownChat.current = selected;
  const scroll = useRef<ScrollView>(null);
  const follower = useRef(createBottomFollower()).current;
  const afterDismiss = useRef<(() => void) | null>(null);
  // On iOS a modal whose screen is hidden while it is still closing never finishes, and no modal opens after it.
  const leave = (open: () => void) => {
    setShowDrawer(false); setShowModels(false); setShowAttach(false);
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
      const [available, history, offered, loaded] = await Promise.all([
        api.models(), api.conversations(), api.tools().catch((cause) => {
          if (cause instanceof DaemonError && cause.status === 401) throw cause;
          return [];
        }), api.loadedModel?.().catch(() => null),
      ]);
      setTools(offered);
      setModels(available);
      setConversations(history);
      if (selected && !incognito && !history.some(({ id }) => id === selected.id)) {
        setSelected(null);
        setEditing(null);
        show([], []);
      }
      setModel(current => available.some(({ id }) => id === current) ? current
        : loaded && available.some(({ id }) => id === loaded) ? loaded : '');
    } catch (cause) {
      report(cause);
    } finally {
      setBusy('');
    }
  }

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => { mounted.current = false; currentTurn.current?.abort(); forgetPrivateFiles(); };
  }, []);

  /**
   * Waits for the reply the host is writing for `chat` and shows what it saved. False when the host is not
   * writing one and has nothing new.
   */
  async function follow(chat: Conversation, known: number): Promise<boolean> {
    if (!api.turnActive || chat.id === INCOGNITO.id) return false;
    // Asked again when the host cannot be reached: this is often called just as the connection broke.
    const version = ++followVersion.current;
    const wanted = () => mounted.current && version === followVersion.current && shownChat.current?.id === chat.id;
    setChecking(true);
    try {
      let active = await withReconnect({
        attempt: () => api.turnActive!(chat.id),
        transient: retryHostRead,
        wanted,
      });
      if (!wanted()) return false;
      if (active) {
        hostTurn.current = chat;
        setBusy('Generating…');
        setStatus('Still writing on the host…');
      }
      // The turn may be waiting behind another user's request rather than being written.
      const turnQueue = !active || !api.queue ? undefined : setInterval(() => {
        void api.queue!().then((state) => {
          if (!wanted() || hostTurn.current?.id !== chat.id) return;
          setStatus(state?.waiting_for_other_user ? waitingForTurn(hostName) : 'Still writing on the host…');
        }, () => undefined);
      }, 3_000);
      try {
        // A wait that fails is asked again: the network is often not back the moment the app is.
        for (let failures = 0; active && wanted();) {
          try {
            const progress = await api.turnProgress?.(chat.id);
            if (progress?.preview) {
              if (!wanted()) return false;
              setThinking(progress.preview.reasoning);
              setStreamed(progress.preview.text);
              setRunning(progress.preview.calls);
              await new Promise(resolve => setTimeout(resolve, 750));
            } else {
              // Older hosts support waiting but have no live preview.
              active = progress?.active === false ? false : await api.turnActive(chat.id, 20);
            }
            failures = 0;
          } catch (cause) {
            if (!retryHostRead(cause) || (failures += 1) > 20) throw cause;
            await new Promise((resolve) => setTimeout(resolve, 1500));
          }
        }
        if (!wanted()) return false;
        // The branch being viewed stays on screen: a reply to it is added to its end.
        const all = await withReconnect({
          attempt: () => api.messages(chat.id),
          transient: retryHostRead,
          wanted,
        });
        if (!wanted()) return false;
        const saved = viewedBranch(all, shown.current.at(-1)?.id);
        show(saved, all);
        if (saved.slice(known).some(m => m.status === 'failed' || m.status === 'cancelled')) unsend();
        return saved.length > known;
      } finally {
        clearInterval(turnQueue);
        if (wanted() && hostTurn.current?.id === chat.id) {
          hostTurn.current = null;
          setThinking('');
          setStreamed('');
          setRunning([]);
          setStatus('');
          setBusy((current) => current === 'Generating…' ? '' : current);
        }
      }
    } catch (cause) {
      if (!wanted()) return false;
      unsend();
      throw cause;
    } finally {
      if (version === followVersion.current) setChecking(false);
    }
  }

  // The system closes the connection of an app it suspends; the host carries on and saves the reply. Ask for
  // a notice when it is done, and catch up on return.
  const resume = useRef<() => void>(() => undefined);
  resume.current = () => {
    if (watchedJob.current) {
      cancelCompletionNotice(watchedJob.current);
      watchedJob.current = null;
    }
    // A stream open when the app was suspended is usually dead without saying so: follow the host’s live preview instead.
    // A host too old to save replies is left alone: its stream is the only copy.
    const turn = currentTurn.current;
    const chat = hostTurn.current;
    if (chat && turn) {
      if (!api.turnState) return;
      void withReconnect({
        attempt: () => api.turnState!(chat.id),
        transient: retryHostRead,
        wanted: () => mounted.current && currentTurn.current === turn,
      }).then((state) => {
        if (state === 'unsupported' || !mounted.current || turn.signal.aborted || currentTurn.current !== turn) return;
        detached.current = true;
        turn.abort();
      }, () => undefined);
      return;
    }
    if (local || !selected || incognito || editing || busy || currentTurn.current) return;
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
        const jobId = `chat:${hostTurn.current.id}`;
        watchedJob.current = jobId;
        noticeWhenDone(
          jobId,
          {
            url: credential.origin + turnPath(hostTurn.current.id, 3600),
            apiKey: credential.apiKey,
            ...(credential.certificateSha256 ? { pin: credential.certificateSha256 } : {}),
          },
          'Reply ready',
          hostTurn.current.title || 'Your chat has a new reply.',
          { screen: 'chat', targetId: hostTurn.current.id },
        );
      }
    });
    return () => listener.remove();
  }, [credential]);

  // Open a specific conversation when deep-linked from a completion notification tap.
  const pendingOpenId = useRef<string | null>(null);
  const openRequested = useRef<(id: string) => void>(() => undefined);
  openRequested.current = (id: string) => {
    if (!id || busy || currentTurn.current) return;
    pendingOpenId.current = null;
    if (shownChat.current?.id === id) {
      if (!local) void follow(shownChat.current, shown.current.length).catch(() => undefined);
      return;
    }
    const existing = conversations.find((chat) => chat.id === id);
    if (existing) {
      void openConversation(existing);
      return;
    }
    const version = followVersion.current;
    void withReconnect({
      attempt: () => api.conversations(), transient: retryHostRead,
      wanted: () => mounted.current && version === followVersion.current && !currentTurn.current,
    }).then((history) => {
      if (!mounted.current || version !== followVersion.current || currentTurn.current) return;
      setConversations(history);
      const found = history.find((chat) => chat.id === id) ?? { id, title: 'Chat' };
      void openConversation(found);
    }, () => undefined);
  };
  useEffect(() => {
    if (!requestedConversation?.id) return;
    pendingOpenId.current = requestedConversation.id;
    openRequested.current(requestedConversation.id);
  }, [requestedConversation?.nonce]);
  useEffect(() => {
    if (!busy && !currentTurn.current && pendingOpenId.current) {
      openRequested.current(pendingOpenId.current);
    }
  }, [busy]);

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
      const prepare = (interrupt: boolean) => api.prepare(id, undefined, (waiting) =>
        setBusy((current) => current && (waiting ? waitingForTurn(hostName) : 'Preparing chat model…')), interrupt);
      try {
        await prepare(false);
      } catch (cause) {
        if (!interruptsRunningWork(cause)) throw cause;
        if (!await new Promise<boolean>((resolve) => Alert.alert('Change the model?',
          'You have a reply or an agent running on this host. Changing the model stops it.', [
            { text: 'Cancel', style: 'cancel', onPress: () => resolve(false) },
            { text: 'Change model', style: 'destructive', onPress: () => resolve(true) },
          ], { cancelable: true, onDismiss: () => resolve(false) }))) return;
        await prepare(true);
      }
      setModel(id);
    } catch (cause) {
      report(cause);
    } finally {
      setBusy('');
    }
  }

  /** Runs `proceed` once the incognito chat on screen, if any, may be thrown away. */
  function discardThen(proceed: () => void) {
    if (!incognito) return proceed();
    // What was typed for the incognito chat goes with it, not into the chat opened next.
    const discard = () => { setQueue([]); setDraft(''); setAttachments([]); forgetPrivateFiles(); proceed(); };
    if (!messages.length) return discard();
    Alert.alert('Discard this chat?', 'An incognito chat is not saved.', [
      { text: 'Keep', style: 'cancel' },
      { text: 'Discard', style: 'destructive', onPress: discard },
    ], { cancelable: true });
  }

  function invalidateFollow() {
    followVersion.current++;
    setChecking(false);
  }

  async function openConversation(conversation: Conversation) {
    invalidateFollow();
    const version = followVersion.current;
    follower.follow();
    // Queued messages were written for the chat being left: they are not sent to another one.
    unsend();
    setShowDrawer(false);
    setBusy('Loading conversation…');
    setError('');
    try {
      const all = await withReconnect({
        attempt: () => api.messages(conversation.id), transient: retryHostRead,
        wanted: () => mounted.current && version === followVersion.current,
      });
      if (!mounted.current || version !== followVersion.current) return;
      const saved = chatBranch(all);
      setEditing(null);
      show(saved, all);
      resetWeb();
      setSelected(conversation);
      shownChat.current = conversation;
      setBusy('');
      // A reply started before the app was closed, or from another device, may still be on its way.
      if (!local) await follow(conversation, saved.length);
    } catch (cause) {
      if (mounted.current && (version === followVersion.current || shownChat.current?.id === conversation.id)) {
        unsend();
        report(cause);
      }
    } finally {
      if (version === followVersion.current) setBusy((current) => current === 'Loading conversation…' ? '' : current);
    }
  }

  function newChat(private_ = false) {
    invalidateFollow();
    resetWeb();
    setQueue([]); setSelected(private_ ? INCOGNITO : null); shownChat.current = private_ ? INCOGNITO : null;
    show([], []); setEditing(null); setDraft(''); setAttachments([]); setError(''); setShowDrawer(false);
  }

  async function openWorkspace() {
    if (!workspace || busy) return;
    if (selected) return setShowWorkspace(true);
    setBusy('Creating workspace…');
    try {
      const task = await api.createConversation(draft.trim() || 'Workspace');
      setSelected(task);
      shownChat.current = task;
      setConversations((previous) => [task, ...previous]);
      setShowWorkspace(true);
    } catch (cause) {
      report(cause);
    } finally {
      setBusy('');
    }
  }

  function submit() {
    const prompt = draft.trim();
    if ((!prompt && !attachments.length) || attaching) return;
    const next = { text: prompt, attachments };
    setDraft('');
    setAttachments([]);
    if (checking || busy || currentTurn.current || !model) return setQueue([...queue.current, next]);
    Keyboard.dismiss();
    void send(next);
  }

  useEffect(() => {
    let current = true;
    setSupport(noAttachments);
    void api.attachmentSupport?.(models.find(({ id }) => id === model)).then((next) => { if (current) setSupport(next); }, () => undefined);
    return () => { current = false; };
  }, [model, models]);

  /**
   * Adds the files chosen with `pick` to the next message. They are sent to the host at once; on this device
   * their text is read instead.
   */
  function attach(pick: () => Promise<PickedFile[]>) {
    const run = async () => {
      setError('');
      const refused: string[] = [];
      let picked: PickedFile[] = [];
      try {
        picked = await pick();
        const privately = shownChat.current?.id === INCOGNITO.id ? privateChat.current : null;
        const { accepted, error: unreadable } = local ? { accepted: picked, error: '' } : acceptAttachments(picked, support);
        if (unreadable) refused.push(unreadable);
        for (const [index, file] of accepted.entries()) {
          if (!mounted.current) return;
          if (local) {
            setAttaching(`Reading ${file.name}…`);
            try {
              const text = extractText(file.name, file.mimeType, await file.bytes!());
              setAttachments((current) => [...current, { id: `${Date.now()}-${index}-${file.name}`, name: file.name, type: file.mimeType, sha256: '', text }]);
            } catch (cause) {
              refused.push(errorText(cause));
            }
            continue;
          }
          setAttaching(accepted.length > 1 ? `Sending file ${index + 1} of ${accepted.length} to ${hostName}…` : `Sending ${file.name} to ${hostName}…`);
          const stored = await api.uploadAttachment!({ base64: await file.read(), mimeType: file.mimeType, name: file.name });
          if (privately !== null && privately !== privateChat.current) {
            // The incognito chat this was for was left while it was on its way.
            if (stored.created) void api.deleteAttachment?.(stored.sha256).catch(() => undefined);
            return;
          }
          if (privately !== null) privateFiles.current.set(stored.sha256, !!stored.created || !!privateFiles.current.get(stored.sha256));
          setAttachments((current) => [...current, stored]);
        }
        if (refused.length) setError(refused.join(' '));
      } catch (cause) {
        report(cause);
      } finally {
        for (const file of picked) file.discard?.();
        setAttaching('');
      }
    };
    // On iOS a picker asked for while the sheet is still closing never opens.
    setShowAttach(false);
    if (Platform.OS === 'ios') afterDismiss.current = () => void run(); else void run();
  }

  /** Puts a sent message back in the composer. Sending it makes a new branch beside the old one, as on the desktop app. */
  function edit(message: Message) {
    const at = messages.indexOf(message);
    if (at < 0 || busy) return;
    setEditing(editing ?? { before: messages, draft, attachments });
    setDraft(messageText(message.content));
    setAttachments(attachmentsOf(message.content));
    setError('');
    show(messages.slice(0, at));
  }

  function cancelEdit() {
    if (!editing) return;
    show(editing.before);
    setEditing(null);
    setDraft(editing.draft);
    setAttachments(editing.attachments);
  }

  /** Saves a message of the chat, or for an incognito chat only keeps it on screen. */
  const persist = (chat: Conversation, message: NewMessage): Promise<Message> => chat.id !== INCOGNITO.id
    ? api.createMessage(chat.id, message)
    : Promise.resolve({
      id: `ephemeral-${ephemeral.current += 1}`, parent_id: message.parent_id, role: message.role, content: message.content,
      ...(message.tool_calls?.length ? { tool_calls: message.tool_calls } : {}),
      ...(message.tool_call_id ? { tool_call_id: message.tool_call_id } : {}),
      ...(message.metadata ? { metadata: message.metadata } : {}),
    });

  useEffect(() => {
    if (checking || busy || currentTurn.current || !model || !queued.length) return;
    setQueue(queued.slice(1));
    void send(queued[0]);
  }, [checking, busy, model, queued]);

  /**
   * Sends `prompt`. Null answers the message already at the end of the conversation, which was sent but never
   * replied to; with `again` the shown reply is written anew from the message it answered.
   */
  async function send(outgoing: Outgoing | null, again?: { user: Message; history: Message[] }) {
    follower.follow();
    if (!model || checking || busy || currentTurn.current) return;
    const prompt = outgoing ? outgoing.text : null;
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
    const before = messages;
    // The host keeps what it wrote before a stop or a failure: it is read back once the turn is over.
    let kept = false;
    try {
      const chat = opened = selected ?? await api.createConversation(prompt || outgoing?.attachments[0]?.name || 'New chat');
      if (!selected) {
        setSelected(chat);
        shownChat.current = chat;
        setConversations((previous) => [chat, ...previous]);
      }
      if (turn.signal.aborted) return;
      // The reply may have been saved, or still be on its way, without this app having heard: a second answer
      // would put the first on a branch nobody sees.
      if (prompt === null && !local && await follow(chat, messages.length)) { answered = true; return; }
      const base = selected ? messages : [];
      const content = userContent(prompt ?? '', outgoing?.attachments);
      let turnStart = again ?? (prompt === null ? { user: messages.at(-1)!, history: messages } : null);
      if (!turnStart && chat.id === INCOGNITO.id) {
        const sent = await persist(chat, { parent_id: base.at(-1)?.id ?? null, role: 'user', content });
        turnStart = { user: sent, history: [...base, sent] };
      }
      const { user, history } = turnStart ?? await api.appendUserMessage(chat.id, base, content);
      stored = true;
      setEditing(null);
      setStats(undefined);
      show(history);
      known = history.length;
      if (turn.signal.aborted) return;
      // Named for its conversation, the reply is saved by the host even if this app is closed meanwhile.
      // An incognito chat is never named to the host, which then keeps nothing of it.
      const saving = !local && chat.id !== INCOGNITO.id && api.turnActive ? { conversation: chat.id, parent: user.id } : undefined;
      if (saving) { hostTurn.current = chat; allowCompletionNotice(); }
      let hostSaved: Message[] | null = null;
      const transcript: TranscriptMessage[] = [];
      const calls: ToolCall[] = [];
      // What the model reasoned since its last tool round; saved with the message it led to.
      let thought = '';
      const asked = prompt || messageText(user.content);
      const activeModel = models.find(({ id }) => id === model);
      // Memory is off in an incognito chat.
      const remembered = asked && chat.id !== INCOGNITO.id
        ? await api.recall?.(asked, activeModel?.capabilities?.tools !== false).catch(() => null)
        : null;
      if (turn.signal.aborted) return;
      // Sent with this turn only: memories are the host's to keep, not part of the conversation.
      const context = [...(remembered ? [{ role: 'system', content: remembered }] : []), ...chatContext(history)];
      let fast = false;
      const answer = await api.chat(model, context, turn.signal, {
        onGeneration: info => {
          fast = !!info.decode_duration_ms && (info.completion_tokens ?? 0) * 1000 >= 20 * info.decode_duration_ms;
          setStats({ user: user.id, label: generationLabel(info) });
        },
        onToken: (token) => { setStatus(''); setStreamed((text) => text + token); },
        onReasoning: (text) => { thought += text; setStatus(''); setThinking(thought); },
        onToolCall: (call) => {
          const index = calls.findIndex(item => item.pending && item.call_id === call.call_id);
          if (index < 0) calls.push(call);
          else calls[index] = call;
          setRunning([...calls]);
          setStatus('');
        },
        onStatus: (text, queued) => setStatus(queued ? waitingForTurn(hostName) : text),
        onSaved: (stored) => { hostSaved = stored; },
        onTranscript: (message) => {
          if (message.role === 'assistant') {
            transcript.push({ ...message, reasoning_content: message.reasoning_content || thought });
            thought = '';
            setThinking('');
            setStreamed('');
            const pending = toolCallsOf([{ ...message, id: '', parent_id: null }]).get('') ?? [];
            calls.push(...pending.map(call => ({ ...call, pending: true })));
            setRunning([...calls]);
          } else transcript.push(message);
        },
      }, enabledTools.map(({ name }) => name), workspace ? { conversation: chat.id, parent: user.id } : saving);
      if (!selected && !local && chat.id !== INCOGNITO.id && asked && answer.trim() && !turn.signal.aborted &&
          (titles === 'always' || (titles === 'fast' && fast))) {
        void api.suggestTitle?.(chat, model, asked, answer).then(updated => {
          if (!updated || !mounted.current) return;
          const replace = (entry: Conversation) => entry.id === chat.id && entry.title === chat.title ? updated : entry;
          setConversations(prev => prev.map(replace));
          setSelected(prev => prev && replace(prev));
        }).catch(() => undefined);
      }
      if (hostSaved) {
        answered = true;
        show([...history, ...hostSaved as Message[]]);
        return;
      }
      if (turn.signal.aborted) return;
      answered = true;
      let parent = user.id;
      const saved = [...history];
      for (const entry of transcript) {
        const step = await persist(chat, {
          parent_id: parent, role: entry.role, content: entry.content ?? '',
          tool_calls: entry.tool_calls ?? null, tool_call_id: entry.tool_call_id ?? null,
          ...(entry.role === 'assistant' ? { model, ...reasoningMetadata(entry.reasoning_content) } : {}),
        });
        saved.push(step);
        parent = step.id;
      }
      if (answer.trim()) {
        saved.push(await persist(chat, { parent_id: parent, role: 'assistant', content: answer, model, ...reasoningMetadata(thought) }));
      }
      const generated = generatedMediaMessage(calls);
      if (generated) saved.push(await persist(chat, { parent_id: saved.at(-1)!.id, ...generated, model }));
      show(saved);
    } catch (cause) {
      // A stream that broke is not a reply that failed: the host may still be writing it, or have saved it.
      const lost = mounted.current && hostTurn.current && opened && !answered && (detached.current || !turn.signal.aborted) &&
        (detached.current || !(cause instanceof DaemonError) || cause.status === undefined || cause.status === 409);
      if (lost) {
        currentTurn.current = null;
        if (await follow(opened!, known).catch(() => false)) {
          // What the host saved of a reply that was stopped elsewhere, or failed, is not an answer: the queue waits.
          const ends = shown.current.slice(known).map(({ status }) => status);
          if (!ends.includes('cancelled') && !ends.includes('failed')) { answered = true; return; }
          kept = failed = true;
          if (ends.includes('failed')) report(cause);
          return;
        }
      }
      if (answered || !turn.signal.aborted) { failed = true; report(cause); }
    } finally {
      if (mounted.current && !answered && opened && hostTurn.current?.id === opened.id) {
        kept = await follow(opened, known).catch(() => false);
      }
      if (hostTurn.current?.id === opened?.id) hostTurn.current = null;
      detached.current = false;
      const stopped = turn.signal.aborted && !answered;
      // A turn that failed or was stopped does not carry on with the queue: what was not sent goes back to the composer.
      if (!stored || failed || stopped) unsend(stored || !outgoing ? [] : [outgoing]);
      if (stopped && !kept) setError('Generation stopped. Unfinished replies are not saved.');
      // The reply being replaced is still saved: show it again when no new one took its place.
      if (again && !kept && (failed || stopped) && shownChat.current?.id === opened?.id) show(before);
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
  const unanswered = !!selected && !busy && !checking && !editing && !queued.length && messages.at(-1)?.role === 'user';
  const modelName = (id: string) => friendlyName(id, models.find(entry => entry.id === id)?.name);
  const blank = !messages.some(({ role }) => role === 'user' || role === 'assistant');
  const redo = useMemo(() => model && selected && !editing ? regenerationPoint(messages) : null, [model, selected, editing, messages]);
  const points = useMemo(() => branchPoints(messages), [messages]);
  const idle = !checking && !busy && !queued.length;
  // Not while a message is being edited: its replacement belongs where the edit began.
  const branchSwitch = (id: string) => <BranchSwitch messages={tree} id={id} disabled={!idle || !!editing}
    onSelect={(to) => show(chatBranch(tree, latestBranchTip(tree, to)))} />;
  const [voiceSetup, setVoiceSetup] = useState(false);
  const [chatSettings, setChatSettings] = useState(false);
  const insert = (words: string) => setDraft(old => [old, words].filter(Boolean).join(' '));
  const launch = !hiddenModes.includes('Voice') && offerVoice(voiceHost?.features, !messages.length && !tree.length, draft,
    !idle || !!editing || !!attaching || !!attachments.length || !!streamed || !!thinking || incognito);
  const sendable = !!draft.trim() || attachments.length > 0;
  const thoughts = useMemo(() => turnReasoning(messages, message => ({
    key: message.id, role: message.role, reasoning: reasoningOf(message),
  })), [messages]);
  const savedCalls = useMemo(() => groupCalls(messages, toolCallsOf(messages)), [messages]);
  const savedMedia = useMemo(() => mediaByMessage(messages), [messages]);
  const toggleTool = (name: string) => onDisabledTools(disabledTools.includes(name)
    ? disabledTools.filter((other) => other !== name) : [...disabledTools, name]);
  const groupOf = (tool: Tool) => tool.server_name ?? (local ? 'On this device' : 'Built in');
  const toolGroups = [...new Set(offeredTools.map(groupOf))];

  return <KeyboardScreen>
    <View style={styles.topBar}>
      <IconButton icon={PanelLeft} label="Conversations" onPress={() => { Keyboard.dismiss(); setShowDrawer(true); }} />
      {location?.(selected?.title ?? 'New chat', !!busy)
        ?? <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>{selected?.title ?? (workspace ? 'New task' : 'New chat')}</Text>}
      <Pressable accessibilityRole="button" accessibilityLabel="Choose model" disabled={!!busy}
        hitSlop={6} style={[styles.chip, styles.modelPicker, !!busy && styles.disabled]} onPress={() => setShowModels(true)}>
        <Text numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.chipText}>{modelName(model) || 'Choose model'}</Text><Glyph icon={ChevronDown} size={14} />
      </Pressable>
      <IconButton icon={SquarePen} label={workspace ? 'New task' : 'New chat'} disabled={!!busy} onPress={() => discardThen(newChat)} />
    </View>
    {workspace ? <View style={[styles.row, { paddingHorizontal: 14, paddingVertical: 6 }]}>
      <Pressable accessibilityRole="button" hitSlop={6} onPress={onOpenAgent}>
        <Text style={[styles.chipText, { color: palette.accent }]}>Chat</Text>
      </Pressable>
      <Text style={[styles.listMeta, styles.flex]}>Device agent · Web {enabledTools.some((tool) => tool.network) ? 'on' : 'off'}</Text>
      <Pressable style={[styles.chip, !!busy && styles.disabled]} accessibilityRole="button"
        disabled={!!busy} onPress={() => void openWorkspace()}>
        <Text style={styles.chipText}>Files & terminal</Text>
      </Pressable>
    </View> : null}
    {workspace && selected && showWorkspace ? <AgentWorkspaceSheet key={selected.id} api={workspace} id={selected.id}
      close={() => setShowWorkspace(false)} /> : null}
    {incognito ? <View style={[styles.row, { paddingHorizontal: 14, paddingVertical: 6, borderBottomWidth: 1, borderColor: palette.line }]}>
      <Text accessibilityLiveRegion="polite" style={[styles.listMeta, styles.flex]}>Incognito. Nothing is saved, and memory is off.</Text>
      <Pressable accessibilityRole="button" accessibilityLabel="Leave incognito" accessibilityState={{ disabled: !!busy }} disabled={!!busy}
        hitSlop={10} style={!!busy && styles.disabled} onPress={() => discardThen(newChat)}>
        <Text style={[styles.chipText, { color: palette.accent }]}>Leave</Text>
      </Pressable>
    </View> : null}
    {error ? <ErrorText message={error} style={{ margin: 10 }} /> : null}
    {blank && !streamed && !thinking && !running.length && !queued.length ? <Pressable accessible={false} style={styles.empty} onPress={Keyboard.dismiss}>
      <Text style={styles.brand}>{workspace ? 'Device agent' : incognito ? 'Incognito chat' : 'Brazier'}</Text>
      <Text style={styles.emptyText}>{workspace
        ? (model ? 'Give the agent a task. It can calculate and work with text files. Choose Tools to allow web requests.'
          : 'Choose a tool-calling GGUF model. Tasks and workspace files stay on this device.')
        : model ? (incognito ? 'Nothing here is saved, and memory is off.'
        : local ? 'Replies are generated on this device.' : `Connected to ${hostName}.`)
        : local && !models.length && !busy ? 'Add a model to chat on this device.' : 'Choose a chat model to start.'}</Text>
      {!model && !busy ? (local && !models.length
        ? <Action label="Add a model" onPress={onOpenModels!} />
        : <Action label="Choose model" onPress={() => setShowModels(true)} />) : null}
    </Pressable> : <ScrollView style={styles.flex} contentContainerStyle={styles.messages} ref={scroll}
      onContentSizeChange={() => { if (follower.following()) scroll.current?.scrollToEnd({ animated: false }); }}
      scrollEventThrottle={64} onScroll={({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) =>
        follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height })} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {messages.map((message) => {
        const calls = savedCalls.get(message.id);
        const reasoning = thoughts.get(message.id);
        const media = savedMedia.media.get(message.id);
        const root = points.get(message.id);
        const written = message.role === 'user' || message.role === 'assistant';
        const text = messageText(message.content) || (calls || media || reasoningOf(message) ? '' : 'Non-text message');
        if (message.role === 'user' && root === message.id) {
          const files = attachmentsOf(message.content).filter((file) => file.text);
          const editable = idle && (typeof message.content === 'string' || attachmentsOf(message.content).length > 0);
          return <View key={message.id} style={{ gap: 6 }}>
            {text && !(files.length && text === 'Non-text message') ? <View style={styles.userBubble}><Text selectable style={styles.body}>{text}</Text></View> : null}
            {files.length ? <View style={[styles.row, { justifyContent: 'flex-end' }]}>
              {files.map((file) => <View key={file.id} accessible accessibilityLabel={`Attached file ${file.name}`} style={styles.chip}>
                <Glyph icon={attachmentIcon(file.type)} size={15} /><Text numberOfLines={1} style={styles.chipText}>{file.name}{file.text?.truncated ? ' · cut short' : ''}</Text>
              </View>)}
            </View> : null}
            {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
            <View style={{ flexDirection: 'row', alignSelf: 'flex-end', alignItems: 'center', gap: 14 }}>
              {editable ? <Pressable accessibilityRole="button" accessibilityLabel="Edit and resend as a new branch" hitSlop={10}
                onPress={() => edit(message)}><View style={styles.inline}><Glyph icon={Pencil} size={14} /><Text style={styles.listMeta}>Edit</Text></View></Pressable> : null}
              {branchSwitch(message.id)}
            </View>
          </View>;
        }
        // Under the last message of a reply: the switch between replies, and for the newest reply, writing it again.
        const last = root && message.id === messages.at(-1)?.id;
        const under = root ? <View key={`${message.id}-branch`} style={{ flexDirection: 'row', alignItems: 'center', gap: 14 }}>
          {last && redo && idle ? <Pressable accessibilityRole="button" accessibilityLabel="Regenerate reply"
            hitSlop={6} onPress={() => void send({ text: messageText(redo.user.content), attachments: [] }, redo)}>
            <View style={styles.inline}><Glyph icon={RotateCw} size={14} /><Text style={styles.listMeta}>Regenerate</Text></View>
          </Pressable> : null}
          {branchSwitch(root)}
        </View> : null;
        if ((!text && !media && !calls?.length && !reasoning) || !written || (!media && savedMedia.moved.has(message.id))) return under;
        if (message.role === 'user') {
          return [<View key={message.id} style={{ gap: 6 }}>
            {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
          </View>, under];
        }
        return [<View key={message.id} style={styles.assistant}>
          {reasoning ? <Reasoning text={reasoning} /> : null}
          {text ? <Markdown text={text} /> : null}
          {calls?.length ? <ToolCalls calls={calls} /> : null}
          {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
        </View>, under];
      })}
      {running.length ? <View style={styles.assistant}>
        <ToolCalls calls={running} />
        {credential ? <MediaList credential={credential} blobs={toolCallMedia(running)} /> : null}
      </View> : null}
      {thinking || streamed ? <View style={styles.assistant}>
        <Reasoning live={!streamed} text={thinking} />
        {streamed ? <Markdown text={streamed} /> : null}
      </View> : null}
      {unanswered ? <View style={{ gap: 6, alignItems: 'flex-start' }}>
        <Text style={styles.listMeta}>This message has no reply.</Text>
        <Action label="Retry" quiet disabled={!model} onPress={() => void send(null)} />
      </View> : null}
      {stats?.label && messages.some(m => m.id === stats.user) ? <Text style={styles.listMeta}>{stats.label}</Text> : null}
      <Queued messages={queued.map(outgoingLabel)} onRemove={(index) => setQueue(queued.filter((_, at) => at !== index))} />
    </ScrollView>}
    {busy ? <Busy inline label={generating && status ? status : busy} /> : attaching ? <Busy inline label={attaching} /> : null}
    {editing ? <View style={[styles.row, { paddingHorizontal: 16, paddingTop: 4 }]}>
      <Text style={[styles.listMeta, styles.flex]}>Editing a message. Sending it starts a new branch.</Text>
      <Pressable accessibilityRole="button" accessibilityLabel="Cancel edit" accessibilityState={{ disabled: !!busy }} disabled={!!busy}
        hitSlop={10} onPress={cancelEdit}>
        <Text style={[styles.chipText, { color: palette.accent }]}>Cancel</Text>
      </Pressable>
    </View> : null}
    {attachments.length ? <View style={[styles.row, { paddingHorizontal: 12, paddingTop: 6 }]}>
      {attachments.map((file) => <Pressable key={file.id} accessibilityRole="button" accessibilityLabel={`Remove ${file.name}`}
        style={styles.chip} onPress={() => setAttachments((current) => current.filter(({ id }) => id !== file.id))}>
        <Glyph icon={attachmentIcon(file.type)} size={15} /><Text numberOfLines={1} style={styles.chipText}>{file.name}</Text><Glyph icon={X} size={14} />
      </Pressable>)}
    </View> : null}
    <View style={styles.composer}>
      {api.uploadAttachment || local ? <IconButton icon={Paperclip} label="Attach files" disabled={!!attaching} onPress={() => setShowAttach(true)} /> : null}
      {offeredTools.length ? <IconButton icon={enabledTools.length ? Wrench : CircleOff}
        disabled={!!workspace && !!busy} label={`Tools, ${enabledTools.length} of ${offeredTools.length} on`} onPress={() => setShowTools(true)} /> : null}
      {voiceHost ? <VoiceButton host={voiceHost} mode="dictate" disabled={!idle} insert={insert} /> : null}
      <TextInput accessibilityLabel="Message" placeholder={workspace ? 'Describe a task' : local ? 'Message a model on this device' : `Message ${hostName}`}
        style={styles.composeInput} value={draft} onChangeText={setDraft} multiline />
      {generating ? <Pressable accessibilityRole="button" accessibilityLabel="Stop" hitSlop={6} style={styles.send}
        onPress={stop}><Square size={15} color={palette.onAccent} fill={palette.onAccent} /></Pressable> : null}
      {launch && voiceHost ? <VoiceButton host={voiceHost} mode="voice" insert={insert} /> : !generating || sendable ? <Pressable accessibilityRole="button" accessibilityLabel={busy ? 'Queue message' : 'Send'} hitSlop={6}
        disabled={!sendable || !!attaching || (!model && !busy)} style={[styles.send, (!sendable || !!attaching || (!model && !busy)) && styles.disabled]}
        onPress={submit}><ArrowUp size={21} color={palette.onAccent} /></Pressable> : null}
    </View>

    {voiceHost && voiceSetup ? <VoiceSheet host={voiceHost} mode="setup" close={() => setVoiceSetup(false)} insert={insert} /> : null}
    {chatSettings && voiceHost?.manage ? <HostPreferences client={voiceHost.client} initial="Chat"
        onClose={() => setChatSettings(false)} onSaved={() => void voiceHost.client.runtimeSettings().then(settings => {
          const id = settings.default_chat_model;
          if (typeof id === 'string' && models.some(m => m.id === id) && !selected) setModel(id);
          setDefault(typeof id === 'string' ? id : '');
        }, () => {})} /> : null}
    <Sheet title="Chat models" visible={showModels} onClose={() => setShowModels(false)} onDismiss={dismissed}>
      <ScrollView>
        {models.length === 0 ? <Text style={[styles.emptyText, { padding: 18 }]}>
          {workspace ? 'Add a GGUF model that supports tool calling.' : local ? 'No models on this device yet.' : 'No chat models on this host. Add one on the host, then refresh.'}</Text> : null}
        {models.map(({ id }) => <Pressable key={id} accessibilityRole="button" accessibilityState={{ selected: id === model }}
          style={[styles.listItem, id === model && styles.listItemOn]} onPress={() => void chooseModel(id)}>
          <SelectionMark selected={id === model} />
          <Text style={styles.listText}>{modelName(id)}</Text>
        </Pressable>)}
        <View style={{ padding: 18 }}>{local
          ? <Action label="Manage models" quiet onPress={() => leave(onOpenModels!)} />
          : <Action label="Refresh" quiet disabled={!!busy} onPress={() => void refresh()} />}</View>
      </ScrollView>
    </Sheet>

    <Sheet title="Attach files" visible={showAttach} onClose={() => setShowAttach(false)} onDismiss={dismissed}>
      {local ? null : <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => attach(pickLibraryMedia)}>
        <Glyph icon={Images} size={19} />
        <View style={styles.flex}>
          <Text style={styles.listText}>Photos</Text>
          <Text style={styles.listMeta}>{support.image ? (support.video ? 'Photos and videos' : 'Photos') + ' from your library.'
            : 'The chosen model does not read images.'}</Text>
        </View>
      </Pressable>}
      <Pressable accessibilityRole="button" style={styles.listItem} onPress={() => attach(pickFiles)}>
        <Glyph icon={FileText} size={19} />
        <View style={styles.flex}>
          <Text style={styles.listText}>Files</Text>
          <Text style={styles.listMeta}>{local ? 'Text files, and the text of Word (.docx), RTF and HTML documents. A long file is cut short.'
            : `Documents such as PDF, Word, text and CSV${support.audio ? ', and audio' : ''}.`}</Text>
        </View>
      </Pressable>
    </Sheet>

    <Sheet title={`Tools · ${enabledTools.length} of ${offeredTools.length} on`} visible={showTools} onClose={() => setShowTools(false)}>
      <ScrollView>
        {local ? <Text style={[styles.listMeta, { paddingHorizontal: 18, paddingBottom: 8 }]}>
          {workspace ? 'Enabling web access allows the agent to include task and file contents in requests. Only enable it for trusted tasks. ' : ''}
          These run on this phone. Tools with a globe icon send the search or the address to the web when the model uses them.</Text> : null}
        <View style={[styles.row, { paddingHorizontal: 18, paddingBottom: 8 }]}>
          <Action label="All" quiet onPress={() => onDisabledTools([])} />
          <Action label="None" quiet onPress={() => onDisabledTools(offeredTools.map(({ name }) => name))} />
        </View>
        {toolGroups.map((group) => <View key={group}>
          <Text style={[styles.section, { paddingHorizontal: 18 }]}>{group}</Text>
          {offeredTools.filter((tool) => groupOf(tool) === group).map((tool) => {
            const on = !disabledTools.includes(tool.name);
            return <Pressable key={tool.name} accessibilityRole="switch" accessibilityState={{ checked: on }}
              accessibilityHint={tool.network ? "Uses the internet" : undefined}
              style={styles.listItem} onPress={() => toggleTool(tool.name)}>
              <SelectionMark selected={on} />
              <View style={styles.flex}>
                <View style={styles.inline}><Text style={styles.listText}>{tool.title || tool.name}</Text>{tool.network ? <Glyph icon={Globe} size={15} /> : null}</View>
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
          <DrawerHeader subtitle={hostName} />
          <View style={{ paddingHorizontal: 18, gap: 8 }}>
            <Action label={workspace ? 'New task' : 'New chat'} disabled={!!busy} onPress={() => discardThen(newChat)} />
            {workspace ? null : <Action label={incognito ? 'Leave incognito' : 'Incognito chat'} quiet disabled={!!busy}
              onPress={() => incognito ? discardThen(newChat) : newChat(true)} />}
          </View>
          <Text style={[styles.section, { paddingHorizontal: 18 }]}>{workspace ? 'Tasks' : 'Conversations'}</Text>
          <Conversations task={!!workspace} api={api} conversations={conversations} selectedId={selected?.id} disabled={!!busy}
            loading={busy === 'Refreshing…'} onOpen={(chat) => discardThen(() => void openConversation(chat))}
            onRenamed={(chat) => {
              setConversations((current) => current.map((entry) => entry.id === chat.id ? chat : entry));
              setSelected((current) => current?.id === chat.id ? chat : current);
            }}
            onDeleted={(id) => {
              setConversations((current) => current.filter((entry) => entry.id !== id));
              if (selected?.id === id) { resetWeb(); setSelected(null); setEditing(null); show([], []); }
            }}
            onUnauthorized={(cause) => {
              if (!(cause instanceof DaemonError && cause.status === 401)) return false;
              onUnauthorized(cause);
              return true;
            }} />
          <View style={styles.drawerLinks}>
            {workspace || !hiddenModes.includes('Agent') ? <DrawerLink icon={workspace ? MessagesSquare : Bot}
              label={workspace ? 'Chat' : 'Agent'} onPress={() => leave(onOpenAgent)} /> : null}
            {!hiddenModes.includes('Generate') ? <DrawerLink icon={Sparkles} label="Generate" onPress={() => leave(onOpenGenerate)} /> : null}
            {onOpenZots && !hiddenModes.includes('Zots') ? <DrawerLink icon={Orbit} label="Zots" count={zotUnreadCount}
              onPress={() => leave(onOpenZots)} /> : null}
            {voiceHost?.features.voice_enabled && !hiddenModes.includes('Voice') ? <DrawerLink icon={Mic} label="Voice"
              disabled={!idle} onPress={() => leave(() => setVoiceSetup(true))} /> : null}
            {local ? <DrawerLink icon={Library} label="Models" onPress={() => leave(onOpenModels!)} /> : null}
            {voiceHost?.manage ? <DrawerLink icon={SlidersHorizontal} label="Chat settings" onPress={() => leave(() => setChatSettings(true))} /> : null}
            <DrawerLink icon={Settings2} label="Settings" onPress={() => leave(onOpenSettings)} />
          </View>
        </SafeAreaView>
        <Pressable style={styles.flex} accessibilityLabel="Close conversations" onPress={() => setShowDrawer(false)} />
      </View>
    </Modal>
  </KeyboardScreen>;
}
