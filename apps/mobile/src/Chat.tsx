import { turnReasoning } from './turnReasoning.ts';
import { AudioLines, Bot, ChevronLeft, ChevronRight, CircleX, FileText, Film, FolderOpen, Ghost, Globe, Images, Menu, Mic, Pencil, Plus, RotateCw, Share as ShareIcon, SlidersHorizontal, SquarePen, Wrench, X, type LucideIcon } from 'lucide-react-native';
import { chatModelDetail, isRemoteModel } from './hostModels.ts';
import { friendlyName } from './modelNames.ts';
import { offerVoice } from './voice.ts';
import { HostPreferences } from './HostPreferences.tsx';
import { VoiceSheet, VoiceButton, type VoiceHost } from './Voice.tsx';
import { withReconnect } from './reconnect.ts';
import { createBottomFollower } from './bottomFollower.ts';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, AppState, Keyboard, Platform, Pressable, ScrollView, Share, Text, View,
} from 'react-native';
import {
  generationLabel, attachmentsOf, branchPoints, indexBranchSiblings, chatBranch, chatContext, DaemonError, interruptsRunningWork, latestBranchTip, messageText, reasoningOf,
  regenerationPoint, toolCallsOf, turnPath, userContent, viewedBranch, waitingForTurn,
  type Attachment, type AttachmentSupport, type Conversation, type Credential, type Message, type Model, type Tool, type ToolCall,
  type TranscriptMessage,
} from './api.ts';
import { acceptAttachments } from './attachments.ts';
import { allowCompletionNotice, cancelCompletionNotice, noticeWhenDone } from './backgroundWait.ts';
import { AgentWorkspaceSheet } from './AgentWorkspace.tsx';
import { WEB_TOOLS, type AgentWorkspace } from './local/agent.ts';
import { Conversations } from './Conversations.tsx';
import { createChatDrafts, hasDraft, INCOGNITO, type Outgoing } from './chatDrafts.ts';
import type { ChatBackend } from './local/engine.ts';
import type { NewMessage } from './local/conversations.ts';
import { extractText } from './local/documents.ts';
import { Markdown } from './Markdown.tsx';
import { generatedMediaMessage, mediaByMessage, toolCallMedia } from './media.ts';
import { forgetBlobFile } from './blobFiles.ts';
import { MediaList } from './Media.tsx';
import { pickFiles, pickLibraryMedia, type PickedFile } from './photos.ts';
import { useTheme } from './theme.ts';
import type { ItemRequest } from './navigation.ts';
import { WorkspaceDrawer, type Mode, type Navigation } from './WorkspaceDrawer.tsx';
import { SettingSwitch } from './SettingsUI.tsx';
import { Glyph, Action, Busy, Composer, dragDismiss, EmptyState, ErrorText, errorText, Group, Header, IconButton, JumpToLatest, Reasoning, Row, SendButton, StopButton, ToolBar, KeyboardScreen, Queued, Sheet, TextInput, useStyles } from './ui.tsx';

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
  return <ToolBar failed={!!latest.is_error} label={latest.name + (latest.pending ? '…' : latest.is_error ? ' failed' : '')} count={calls.length}>{calls.map((call, index) => <Pressable key={index} accessibilityState={{ expanded: open === index }} accessibilityRole="button" style={styles.card}
    onPress={() => setOpen(open === index ? null : index)}>
    <View style={styles.inline}>
      <Glyph icon={call.is_error ? CircleX : Wrench} size={15} />
      <Text style={styles.label}>{call.name}{call.is_error ? ' failed' : ''}</Text>
    </View>
    {open === index ? <>
      <Text selectable style={styles.mono}>{call.arguments}</Text>
      {call.output ? <Text selectable style={styles.mono}>{call.output}</Text> : null}
    </> : null}
  </Pressable>)}</ToolBar>;
}

const reasoningMetadata = (reasoning?: string | null) =>
  reasoning?.trim() ? { metadata: { reasoning_content: reasoning.trim() } } : {};

const attachmentIcon = (type: string) =>
  type.startsWith('image/') ? Images : type.startsWith('audio/') ? AudioLines : type.startsWith('video/') ? Film : FileText;

const outgoingLabel = ({ text, attachments }: Outgoing) =>
  [text, attachments.map(({ name }) => name).join(', ')].filter(Boolean).join('\n');

const noAttachments: AttachmentSupport = { image: false, audio: false, video: false };

/** Steps through the alternatives to a message: other replies to the same message, or other edits of it. */
function BranchSwitch({ siblings, id, disabled, onSelect }: {
  siblings: readonly Message[]; id: string; disabled: boolean; onSelect: (id: string) => void;
}) {
  const styles = useStyles();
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
  hiddenModes = [], titles, voiceHost, backend: api, onModel, workspace, credential, hostName, modelsRevision = 0, disabledTools, onDisabledTools, onUnauthorized,
  navigation, requestedConversation = null, onOpenModels, onOpenHostModels,
}: {
  hiddenModes?: string[];
  titles?: 'always' | 'fast' | 'never';
  voiceHost?: VoiceHost;
  backend: ChatBackend; onModel?: (id: string) => void; workspace?: AgentWorkspace; credential: Credential | null; hostName: string; modelsRevision?: number;
  disabledTools: readonly string[];
  onDisabledTools: (names: string[]) => void; onUnauthorized: (error: unknown) => void;
  navigation: Navigation;
  requestedConversation?: ItemRequest | null;
  onOpenModels?: () => void;
  onOpenHostModels?: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const local = !!onOpenModels;
  const openLibrary = onOpenModels ?? onOpenHostModels;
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
  const [readingModels, setReadingModels] = useState(false);
  const [modelError, setModelError] = useState('');
  const modelRequest = useRef(0);
  const initialized = useRef(false);
  const preload = useRef<AbortController | null>(null);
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
  const forgetPrivateFiles = () => {
    for (const [sha256, created] of privateFiles.current) {
      if (created) void api.deleteAttachment?.(sha256).catch(() => undefined);
      // The copy this phone kept to show the file goes too.
      if (credential) forgetBlobFile(credential, sha256);
    }
    privateFiles.current.clear();
  };
  const [showAttach, setShowAttach] = useState(false);
  const [attaching, setAttaching] = useState('');
  // While a sent message is being edited the conversation is shown up to it. Cancel goes back to the branch
  // shown `before`, and to what was in the composer.
  const [editing, setEditing] = useState<{ before: Message[]; draft: string; attachments: Attachment[] } | null>(null);
  const [showDrawer, setShowDrawer] = useState(false);
  const [draft, setDraft] = useState('');
  const [drafts] = useState(createChatDrafts);
  const composer = useRef<Outgoing>({ text: '', attachments: [] });
  composer.current = editing ? { text: editing.draft, attachments: editing.attachments } : { text: draft, attachments };
  const composerVersion = useRef(0);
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
  const [busy, setBusy] = useState('Refreshing…');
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
  const [atBottom, setAtBottom] = useState(true);
  const followBottom = () => { follower.follow(); setAtBottom(true); };
  const afterDismiss = useRef<(() => void) | null>(null);
  // On iOS a modal whose screen is hidden while it is still closing never finishes, and no modal opens after it.
  const leave = (open: () => void) => {
    setShowModels(false); setShowAttach(false);
    if (Platform.OS === 'ios') afterDismiss.current = open; else open();
  };
  const dismissed = () => { const open = afterDismiss.current; afterDismiss.current = null; open?.(); };
  const generating = busy === 'Generating…';

  function report(cause: unknown) {
    if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    else setError(errorText(cause));
  }

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    preload.current = controller;
    // Warm the drawer without making chat wait for a full history read. Once
    // the drawer opens it owns refresh, errors and any changes to this list.
    void api.conversations('', controller.signal).then(history => {
      if (!controller.signal.aborted) setConversations(current => current.length ? current : history);
    }, cause => {
      if (!controller.signal.aborted && cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
    });
    void refreshModels();
    return () => {
      controller.abort();
      mounted.current = false;
      currentTurn.current?.abort();
      targetRead.current?.abort();
      forgetPrivateFiles();
    };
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
          { screen: 'chat', targetId: hostTurn.current.id, account: navigation.account },
        );
      }
    });
    return () => listener.remove();
  }, [credential, navigation.account]);

  // Open a specific conversation when deep-linked from a completion notification tap.
  const pendingOpenId = useRef<string | null>(null);
  const targetRead = useRef<AbortController | null>(null);
  const openRequested = useRef<(id: string) => void>(() => undefined);
  openRequested.current = (id: string) => {
    if (!id || busy || attaching || currentTurn.current) return;
    pendingOpenId.current = null;
    targetRead.current?.abort();
    if (shownChat.current?.id === id) {
      if (!local) void follow(shownChat.current, shown.current.length).catch(() => undefined);
      return;
    }
    const existing = conversations.find((chat) => chat.id === id);
    if (existing) {
      discardThen(() => void openConversation(existing));
      return;
    }
    const version = followVersion.current;
    const request = new AbortController();
    targetRead.current = request;
    const wanted = () => mounted.current && !request.signal.aborted && version === followVersion.current && !currentTurn.current;
    void withReconnect({
      attempt: () => api.conversations('', request.signal), transient: retryHostRead, wanted,
    }).then((history) => {
      if (!wanted()) return;
      // The drawer owns the list. An older lookup must not undo a rename or a deletion.
      const found = history.find((chat) => chat.id === id) ?? { id, title: 'Chat' };
      discardThen(() => { if (wanted()) void openConversation(found); });
    }, cause => { if (wanted()) report(cause); });
  };
  useEffect(() => {
    if (!requestedConversation?.id) return;
    requestedConversation.consume();
    pendingOpenId.current = requestedConversation.id;
    openRequested.current(requestedConversation.id);
  }, [requestedConversation?.nonce]);
  useEffect(() => {
    if (!busy && !attaching && !currentTurn.current && pendingOpenId.current) {
      openRequested.current(pendingOpenId.current);
    }
  }, [busy, attaching]);

  function stop() {
    unsend();
    const chat = hostTurn.current;
    if (chat) void api.cancelTurn?.(chat.id).catch(() => undefined);
    currentTurn.current?.abort();
  }

  // Refreshing the picker should never reload a conversation or replace a draft.
  async function refreshModels(manual = false) {
    const request = ++modelRequest.current;
    const active = () => mounted.current && request === modelRequest.current;
    const setup = !initialized.current;
    setReadingModels(true);
    setModelError('');
    try {
      const [available, loaded, offered] = await Promise.all([
        api.models(manual && !!onOpenHostModels),
        setup ? api.loadedModel?.().catch(() => null) : null,
        // Older hosts may not list tools. Chat is still available on those hosts.
        setup ? api.tools().catch(cause => {
          if (cause instanceof DaemonError && cause.status === 401) throw cause;
          return [];
        }) : null,
      ]);
      if (!active()) return;
      initialized.current = true;
      if (offered) setTools(offered);
      setModels(available);
      setModel(current => available.some(({ id }) => id === current) ? current
        : loaded && available.some(({ id }) => id === loaded) ? loaded : '');
    } catch (cause) {
      if (!active()) return;
      if (cause instanceof DaemonError && cause.status === 401) onUnauthorized(cause);
      else setModelError(errorText(cause));
    } finally {
      if (active()) {
        setReadingModels(false);
        if (setup) setBusy(current => current === 'Refreshing…' ? '' : current);
      }
    }
  }

  // A host download may finish while Chat is open. A built-in model may
  // become available on this device between visits to the picker.
  const seenRevision = useRef(modelsRevision);
  useEffect(() => {
    if (seenRevision.current !== modelsRevision || (local && showModels)) void refreshModels();
    seenRevision.current = modelsRevision;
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

  /** Confirm before leaving a private conversation, even from a notification. */
  function discardThen(proceed: () => void) {
    if (shownChat.current?.id !== INCOGNITO.id ||
        (!tree.length && !editing && !hasDraft(composer.current) && !queue.current.length)) return proceed();
    Alert.alert('Discard this chat?', 'The incognito chat, draft and attachments will be discarded.', [
      { text: 'Keep', style: 'cancel' },
      { text: 'Discard', style: 'destructive', onPress: () => proceed() },
    ], { cancelable: true });
  }

  // A failed open leaves the old conversation and its private files intact.
  // New chats receiving their first saved ID keep their existing composer.
  function switchComposer(next: Conversation | null, deleted = false) {
    const from = shownChat.current?.id ?? null;
    const restored = drafts.switchTo(from, next?.id ?? null, composer.current, queue.current, deleted);
    composerVersion.current++;
    setAttaching('');
    if (from === INCOGNITO.id) forgetPrivateFiles();
    if (next?.id === INCOGNITO.id) {
      for (const file of restored.attachments) {
        if (file.sha256) privateFiles.current.set(file.sha256, !!file.created || !!privateFiles.current.get(file.sha256));
      }
    }
    setQueue([]);
    setEditing(null);
    setStats(undefined);
    setDraft(restored.text);
    setAttachments(restored.attachments);
    composer.current = restored;
    setSelected(next);
    shownChat.current = next;
  }

  function invalidateFollow() {
    targetRead.current?.abort();
    followVersion.current++;
    setChecking(false);
  }

  async function openConversation(conversation: Conversation) {
    invalidateFollow();
    const version = followVersion.current;
    followBottom();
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
      switchComposer(conversation);
      show(saved, all);
      resetWeb();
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
    followBottom();
    resetWeb();
    switchComposer(private_ ? INCOGNITO : null);
    show([], []); setError(''); setShowDrawer(false);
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
    if ((!prompt && !attachments.length) || attaching || composerLocked || !readyToSubmit) return;
    const next = { text: prompt, attachments };
    setDraft('');
    setAttachments([]);
    if (checking || busy || currentTurn.current) return setQueue([...queue.current, next]);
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
    const version = composerVersion.current;
    const privately = shownChat.current?.id === INCOGNITO.id;
    const active = () => mounted.current && version === composerVersion.current;
    const run = async () => {
      if (!active()) return;
      setAttaching('Choosing files…');
      setError('');
      const refused: string[] = [];
      let picked: PickedFile[] = [];
      try {
        picked = await pick();
        if (!active()) return;
        const { accepted, error: unreadable } = local ? { accepted: picked, error: '' } : acceptAttachments(picked, support);
        if (unreadable) refused.push(unreadable);
        for (const [index, file] of accepted.entries()) {
          if (!active()) return;
          if (local) {
            setAttaching(`Reading ${file.name}…`);
            try {
              const bytes = await file.bytes!();
              if (!active()) return;
              const text = extractText(file.name, file.mimeType, bytes);
              setAttachments((current) => [...current, { id: `${Date.now()}-${index}-${file.name}`, name: file.name, type: file.mimeType, sha256: '', text }]);
            } catch (cause) {
              refused.push(errorText(cause));
            }
            continue;
          }
          setAttaching(accepted.length > 1 ? `Sending file ${index + 1} of ${accepted.length} to ${hostName}…` : `Sending ${file.name} to ${hostName}…`);
          const base64 = await file.read();
          if (!active()) return;
          const stored = await api.uploadAttachment!({ base64, mimeType: file.mimeType, name: file.name });
          if (!active()) {
            if (privately && stored.created) void api.deleteAttachment?.(stored.sha256).catch(() => undefined);
            return;
          }
          if (privately) privateFiles.current.set(stored.sha256, !!stored.created || !!privateFiles.current.get(stored.sha256));
          setAttachments((current) => [...current, stored]);
        }
        if (active() && refused.length) setError(refused.join(' '));
      } catch (cause) {
        if (active()) report(cause);
      } finally {
        for (const file of picked) file.discard?.();
        if (active()) setAttaching('');
      }
    };
    // On iOS a picker asked for while the sheet is still closing never opens.
    setShowAttach(false);
    if (Platform.OS === 'ios') afterDismiss.current = () => void run(); else void run();
  }

  /** Puts a sent message back in the composer. Sending it makes a new branch beside the old one, as on the desktop app. */
  function edit(message: Message) {
    const at = messages.indexOf(message);
    if (at < 0 || busy || attaching) return;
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
    followBottom();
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
      if (editing) {
        setDraft(editing.draft);
        setAttachments(editing.attachments);
      }
      setEditing(null);
      setStats(undefined);
      show(history);
      known = history.length;
      if (turn.signal.aborted) return;
      // Named for its conversation, the reply is saved by the host even if this app is closed meanwhile.
      // An incognito turn never identifies a conversation for the host to save.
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
  const currentModel = useMemo(() => models.find(entry => entry.id === model), [model, models]);
  const blank = !messages.some(({ role }) => role === 'user' || role === 'assistant');
  const redo = useMemo(() => model && selected && !editing ? regenerationPoint(messages) : null, [model, selected, editing, messages]);
  const points = useMemo(() => branchPoints(messages), [messages]);
  const idle = !checking && !busy && !queued.length;
  const composerLocked = busy === 'Loading conversation…' || (!!editing && !!busy);
  const cannotNavigate = !!busy || !!attaching;
  const siblingsOf = useMemo(() => indexBranchSiblings(tree), [tree]);
  const [voiceSetup, setVoiceSetup] = useState(false);
  const [chatSettings, setChatSettings] = useState(false);
  const insert = (words: string) => setDraft(old => [old, words].filter(Boolean).join(' '));
  const launch = !hiddenModes.includes('Voice') && offerVoice(voiceHost?.features, !messages.length && !tree.length, draft,
    !idle || !!editing || !!attaching || !!attachments.length || !!streamed || !!thinking || incognito);
  // A failed model change must never queue a prompt for the previous model.
  const readyToSubmit = !!model && (!busy || generating);
  const sendable = !!draft.trim() || attachments.length > 0;
  const thoughts = useMemo(() => turnReasoning(messages, message => ({
    key: message.id, role: message.role, reasoning: reasoningOf(message),
  })), [messages]);
  const savedCalls = useMemo(() => groupCalls(messages, toolCallsOf(messages)), [messages]);
  const savedMedia = useMemo(() => mediaByMessage(messages), [messages]);
  // Reuse saved rows as the composer or streamed text changes. Tap handlers
  // still need the latest draft, attachments and sending options.
  const actions = useRef({ edit, send, show });
  actions.current = { edit, send, show };
  const savedRows = useMemo(() => {
    const branchSwitch = (id: string) => {
      const siblings = siblingsOf(id);
      if (siblings.length < 2) return null;
      return <BranchSwitch siblings={siblings} id={id} disabled={!idle || !!editing}
        onSelect={(to) => actions.current.show(chatBranch(tree, latestBranchTip(tree, to)))} />;
    };
    return messages.map((message) => {
      const calls = savedCalls.get(message.id);
      const reasoning = thoughts.get(message.id);
      const media = savedMedia.media.get(message.id);
      const root = points.get(message.id);
      const written = message.role === 'user' || message.role === 'assistant';
      const text = messageText(message.content) || (calls || media || reasoningOf(message) ? '' : 'Non-text message');
      if (message.role === 'user' && root === message.id) {
        const attached = attachmentsOf(message.content);
        const files = attached.filter((file) => file.text);
        const editable = idle && (typeof message.content === 'string' || attached.length > 0);
        return <View key={message.id} style={{ gap: 6 }}>
          {text && !(files.length && text === 'Non-text message') ? <View style={styles.userBubble}><Text selectable style={styles.body}>{text}</Text></View> : null}
          {files.length ? <View style={[styles.row, { justifyContent: 'flex-end' }]}>
            {files.map((file) => <View key={file.id} accessible accessibilityLabel={`Attached file ${file.name}`} style={styles.chip}>
              <Glyph icon={attachmentIcon(file.type)} size={15} /><Text numberOfLines={1} style={styles.chipText}>{file.name}{file.text?.truncated ? ' · cut short' : ''}</Text>
            </View>)}
          </View> : null}
          {media && credential ? <MediaList credential={credential} blobs={media} /> : null}
          <View style={[{ flexDirection: 'row', alignSelf: 'flex-end', alignItems: 'center', gap: 4 }, editable && { marginTop: -6, marginRight: -8, marginBottom: -14 }]}>
            {branchSwitch(message.id)}
            {editable ? <IconButton icon={Pencil} size={15} color={palette.muted} label="Edit and resend as a new branch" onPress={() => actions.current.edit(message)} /> : null}
          </View>
        </View>;
      }
      // Under the last message of a reply: the switch between replies, and for the newest reply, writing it again.
      const last = root && message.id === messages.at(-1)?.id;
      const under = root ? <View key={`${message.id}-branch`} style={{ flexDirection: 'row', alignItems: 'center', gap: 4, marginLeft: -11, marginTop: -10 }}>
        {message.role === 'assistant' && text && text !== 'Non-text message' ? <IconButton icon={ShareIcon} size={16} color={palette.muted} label="Copy or share reply"
          onPress={() => void Share.share({ message: text }).catch(() => undefined)} /> : null}
        {last && redo && idle ? <IconButton icon={RotateCw} size={16} color={palette.muted} label="Regenerate reply"
          onPress={() => void actions.current.send({ text: messageText(redo.user.content), attachments: [] }, redo)} /> : null}
        {branchSwitch(root)}
        {last && stats?.label && idle ? <Text numberOfLines={1} style={[styles.listMeta, styles.flex, { marginLeft: 6 }]}>{stats.label}</Text> : null}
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
    });
  }, [messages, tree, siblingsOf, savedCalls, thoughts, savedMedia, points, idle, editing, redo, stats, credential, styles, palette]);

  const toggleTool = (name: string) => onDisabledTools(disabledTools.includes(name)
    ? disabledTools.filter((other) => other !== name) : [...disabledTools, name]);
  const groupOf = (tool: Tool) => tool.server_name ?? (local ? 'On this device' : 'Built in');
  const toolGroups = [...new Set(offeredTools.map(groupOf))];

  const openDrawer = () => {
    preload.current?.abort();
    Keyboard.dismiss();
    setShowDrawer(true);
  };
  const extraModes: Mode[] = [
    ...(voiceHost?.features.voice_enabled && !hiddenModes.includes('Voice')
      ? [{ id: 'voice', label: 'Voice', icon: Mic, disabled: !idle, onPress: () => setVoiceSetup(true) }] : []),
  ];
  // A chat that has not begun offers to be a private one; after that the button starts another.
  const fresh = !selected && blank && !workspace;
  const remote = !local && !!model && isRemoteModel(currentModel ?? { id: model });
  const subtitle = model ? (remote ? 'Remote · ' : '') + friendlyName(model, currentModel?.name) : 'Choose model';
  const noModels = !model && !models.length;
  const unavailable = noModels && !!modelError;

  return <KeyboardScreen onEdgeSwipe={openDrawer}>
    <Header left={<IconButton filled icon={Menu} label="Menu" onPress={openDrawer} />}
      title={selected?.title ?? (workspace ? 'New task' : 'New chat')} subtitle={subtitle}
      titleLabel={`Choose model. ${model ? subtitle : 'None chosen'}`} titleDisabled={!!busy} onTitle={() => setShowModels(true)}
      right={fresh ? <IconButton filled icon={Ghost} label="Start an incognito chat" disabled={cannotNavigate} onPress={() => newChat(true)} />
        : <IconButton filled icon={SquarePen} size={19} label={workspace ? 'New task' : incognito ? 'Leave incognito' : 'New chat'} disabled={cannotNavigate}
          onPress={() => discardThen(newChat)} />} />
    {workspace && selected && showWorkspace ? <AgentWorkspaceSheet key={selected.id} api={workspace} id={selected.id}
      close={() => setShowWorkspace(false)} /> : null}
    {remote ? <View style={[styles.inline, { justifyContent: 'center', paddingHorizontal: 16, paddingBottom: 6 }]}>
      <Glyph icon={Globe} size={14} color={palette.muted} />
      <Text accessibilityLiveRegion="polite" style={[styles.listMeta, { flexShrink: 1 }]}>
        {incognito ? 'Even in incognito, messages and files go to the remote model server.' : 'Messages and files go to the remote model server.'}
      </Text>
    </View> : null}
    {incognito && !blank ? <View style={[styles.inline, { justifyContent: 'center', paddingBottom: 6 }]}>
      <Glyph icon={Ghost} size={14} color={palette.muted} />
      <Text accessibilityLiveRegion="polite" style={styles.listMeta}>Incognito · Chat history and memory are off.</Text>
    </View> : null}
    {error ? <ErrorText message={error} style={{ marginHorizontal: 16, marginVertical: 6 }} /> : null}
    {blank && !streamed && !thinking && !running.length && !queued.length ? <EmptyState icon={incognito ? Ghost : workspace ? Bot : undefined}
      title={workspace ? 'Device agent' : incognito ? 'Incognito chat' : 'What can I help with?'}>
      {(model ? workspace || incognito : !busy && !readingModels && !unavailable) ? <Text style={styles.emptyText}>{workspace
        ? (model ? 'Give the agent a task. It can calculate and work with text files. Choose Tools to allow web requests.'
          : 'Choose a tool-calling GGUF model. Tasks and workspace files stay on this device.')
        : incognito && model ? 'Brazier keeps this chat out of history and skips memory.'
        : !noModels ? 'Choose a model to start.' : local ? 'Add a model to chat on this device.'
          : onOpenHostModels ? `Add a chat model on ${hostName} to start.`
          : `No chat models on ${hostName}. Ask the host administrator to add one.`}</Text> : null}
      {modelError && !showModels ? <ErrorText message={modelError} /> : null}
      {!model && !busy ? <View style={{ marginVertical: 6 }}>{noModels && (unavailable || readingModels || !openLibrary)
        ? <Action label={readingModels ? 'Refreshing…' : unavailable ? 'Retry' : 'Refresh models'} disabled={readingModels}
            onPress={() => void refreshModels()} />
        : noModels && openLibrary ? <Action label="Add a model" onPress={openLibrary} />
        : <Action label="Choose model" onPress={() => setShowModels(true)} />}</View> : null}
      {navigation.host(!!busy, true)}
    </EmptyState> : <View style={styles.flex}><ScrollView style={styles.flex} contentContainerStyle={styles.messages} ref={scroll}
      onContentSizeChange={() => { if (follower.following()) scroll.current?.scrollToEnd({ animated: false }); }}
      scrollEventThrottle={64} onScroll={({ nativeEvent: { contentOffset, contentSize, layoutMeasurement } }) => {
        follower.scrolled({ top: contentOffset.y, contentHeight: contentSize.height, viewHeight: layoutMeasurement.height });
        setAtBottom(follower.following());
      }} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {savedRows}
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
        <Action small icon={RotateCw} label="Retry" quiet disabled={!model} onPress={() => void send(null)} />
      </View> : null}
      <Queued messages={queued.map(outgoingLabel)} onRemove={(index) => setQueue(queued.filter((_, at) => at !== index))} />
    </ScrollView>
      {atBottom ? null : <JumpToLatest onPress={() => { followBottom(); scroll.current?.scrollToEnd({ animated: true }); }} />}
    </View>}
    {busy ? <Busy inline label={generating && status ? status : busy} /> : attaching ? <Busy inline label={attaching} /> : null}
    {editing ? <View style={[styles.row, { paddingHorizontal: 16, paddingTop: 4 }]}>
      <Text style={[styles.listMeta, styles.flex]}>Editing a message. Sending it starts a new branch.</Text>
      <Pressable accessibilityRole="button" accessibilityLabel="Cancel edit" accessibilityState={{ disabled: cannotNavigate }} disabled={cannotNavigate}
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
    <Composer input={<TextInput accessibilityLabel="Message" placeholder={workspace ? 'Describe a task' : local ? 'Message this device' : `Message ${hostName}`}
      style={styles.composeInput} value={draft} onChangeText={setDraft} editable={!composerLocked} multiline />}
      tools={<>
        {api.uploadAttachment || local ? <IconButton icon={Plus} label="Attach files" disabled={!!attaching || composerLocked} onPress={() => setShowAttach(true)} /> : null}
        {offeredTools.length ? <Pressable accessibilityRole="button" accessibilityLabel={`Tools, ${enabledTools.length} of ${offeredTools.length} on`}
          accessibilityState={{ disabled: !!workspace && !!busy }} disabled={!!workspace && !!busy} hitSlop={4} onPress={() => setShowTools(true)}
          style={({ pressed }) => [styles.chip, pressed && { opacity: 0.6 }, !!workspace && !!busy && styles.disabled]}>
          <Glyph icon={Wrench} size={15} color={enabledTools.length ? palette.soft : palette.muted} />
          <Text style={styles.chipText}>{enabledTools.length || 'Off'}</Text>
        </Pressable> : null}
        {workspace ? <Pressable style={({ pressed }) => [styles.chip, pressed && { opacity: 0.6 }, !!busy && styles.disabled]} accessibilityRole="button"
          accessibilityState={{ disabled: !!busy }} disabled={!!busy} hitSlop={4} onPress={() => void openWorkspace()}>
          <Glyph icon={FolderOpen} size={15} /><Text style={styles.chipText}>Files & terminal</Text>
        </Pressable> : null}
        {workspace && enabledTools.some((tool) => tool.network) ? <View accessible accessibilityLabel="Web access is on" style={styles.inline}>
          <Glyph icon={Globe} size={15} color={palette.accent} /></View> : null}
      </>}
      actions={<>
        {voiceHost ? <VoiceButton host={voiceHost} mode="dictate" disabled={!idle} insert={insert} /> : null}
        {generating ? <StopButton onPress={stop} /> : null}
        {launch && voiceHost ? <VoiceButton host={voiceHost} mode="voice" insert={insert} /> : !generating || sendable
          ? <SendButton label={generating || checking ? 'Queue message' : 'Send'} disabled={!sendable || composerLocked || !!attaching || !readyToSubmit} onPress={submit} /> : null}
      </>} />

    {voiceHost && voiceSetup ? <VoiceSheet host={voiceHost} mode="setup" close={() => setVoiceSetup(false)} insert={insert} /> : null}
    {chatSettings && voiceHost?.manage ? <HostPreferences client={voiceHost.client} initial="Chat"
        onClose={() => setChatSettings(false)} onSaved={() => void voiceHost.client.runtimeSettings().then(settings => {
          const id = settings.default_chat_model;
          if (typeof id === 'string' && models.some(m => m.id === id) && !selected) setModel(id);
          setDefault(typeof id === 'string' ? id : '');
        }, () => {})} /> : null}
    <Sheet title="Models" visible={showModels} onClose={() => setShowModels(false)} onDismiss={dismissed}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        {modelError ? <ErrorText message={modelError} /> : null}
        {readingModels && local ? <Busy inline label="Refreshing…" /> : null}
        {models.length === 0 && !readingModels && !modelError ? <Text style={[styles.emptyText, { paddingVertical: 12 }]}>
          {workspace ? 'Add a GGUF model that supports tool calling.' : local ? 'No models on this device yet.'
            : onOpenHostModels ? `No chat models on ${hostName} yet.` : 'Ask the host administrator to add a chat model, then refresh.'}</Text> : null}
        <Group>
          {models.map((entry) => <Row key={entry.id} title={friendlyName(entry.id, entry.name)} detail={chatModelDetail(entry)} checked={entry.id === model}
            onPress={() => void chooseModel(entry.id)} />)}
        </Group>
        <Group>
          {openLibrary ? <Row icon={Plus} title="Add or manage models" onPress={() => leave(openLibrary)} /> : null}
          {!local || modelError ? <Row icon={RotateCw} title={readingModels ? 'Refreshing…' : 'Refresh list'} trailing={<View />}
            disabled={!!busy || readingModels} onPress={() => void refreshModels(true)} /> : null}
          {voiceHost?.manage && !workspace ? <Row icon={SlidersHorizontal} title="Chat defaults" detail="The model, prompt and sampling new chats start with"
            onPress={() => leave(() => setChatSettings(true))} /> : null}
        </Group>
      </ScrollView>
    </Sheet>

    <Sheet title="Attach" visible={showAttach} onClose={() => setShowAttach(false)} onDismiss={dismissed}>
      <View style={styles.sheetBody}><Group>
        {local ? null : <Row icon={Images} title="Photos" trailing={<View />} onPress={() => attach(pickLibraryMedia)}
          detail={support.image ? (support.video ? 'Photos and videos' : 'Photos') + ' from your library' : 'The chosen model does not read images'} />}
        <Row icon={FileText} title="Files" trailing={<View />} onPress={() => attach(pickFiles)}
          detail={local ? 'Text files, and the text of Word (.docx), RTF and HTML documents. A long file is cut short.'
            : `Documents such as PDF, Word, text and CSV${support.audio ? ', and audio' : ''}`} />
      </Group></View>
    </Sheet>

    <Sheet title="Tools" visible={showTools} onClose={() => setShowTools(false)}>
      <ScrollView contentContainerStyle={styles.sheetBody}>
        <View style={[styles.row, { flexWrap: 'nowrap' }]}>
          <Text style={[styles.listMeta, styles.flex]}>{enabledTools.length} of {offeredTools.length} on. The model decides when to use them.</Text>
          <Action small quiet label="All" onPress={() => onDisabledTools([])} />
          <Action small quiet label="None" onPress={() => onDisabledTools(offeredTools.map(({ name }) => name))} />
        </View>
        {local ? <Text style={styles.listMeta}>
          {workspace ? 'Enabling web access allows the agent to include task and file contents in requests. Only enable it for trusted tasks. ' : ''}
          These run on this phone. Tools with a globe icon send the search or the address to the web when the model uses them.</Text> : null}
        {toolGroups.map((group) => <Group key={group} title={group}>
          {offeredTools.filter((tool) => groupOf(tool) === group).map((tool) => {
            const on = !disabledTools.includes(tool.name);
            return <Pressable key={tool.name} accessibilityRole="switch" accessibilityState={{ checked: on }} accessibilityLabel={tool.title || tool.name}
              accessibilityHint={tool.network ? 'Uses the internet' : undefined}
              style={({ pressed }) => [styles.groupRow, pressed && styles.raisedCard]} onPress={() => toggleTool(tool.name)}>
              <View style={[styles.flex, { gap: 1 }]}>
                <View style={styles.inline}><Text style={[styles.listText, { flex: 0, flexShrink: 1 }]}>{tool.title || tool.name}</Text>{tool.network ? <Glyph icon={Globe} size={14} color={palette.muted} /> : null}</View>
                {tool.description ? <Text numberOfLines={2} style={styles.listMeta}>{tool.description}</Text> : null}
              </View>
              <View pointerEvents="none"><SettingSwitch accessible={false} value={on} /></View>
            </Pressable>;
          })}
        </Group>)}
      </ScrollView>
    </Sheet>

    <WorkspaceDrawer open={showDrawer} onClose={() => setShowDrawer(false)} navigation={navigation} extra={extraModes} current={workspace ? 'agent' : 'chat'}
      busy={cannotNavigate} title={workspace ? 'Tasks' : 'Chats'} newLabel={workspace ? 'New task' : 'New chat'} newDisabled={cannotNavigate} onNew={() => discardThen(newChat)}>
      <Conversations open={showDrawer} task={!!workspace} api={api} conversations={conversations} onRefreshed={setConversations}
        selectedId={selected?.id} disabled={cannotNavigate}
        loading={busy === 'Refreshing…'} onOpen={(chat) => discardThen(() => void openConversation(chat))}
        onRenamed={(chat) => {
          setConversations((current) => current.map((entry) => entry.id === chat.id ? chat : entry));
          setSelected((current) => current?.id === chat.id ? chat : current);
        }}
        onDeleted={(id) => {
          setConversations((current) => current.filter((entry) => entry.id !== id));
          drafts.remove(id);
          if (shownChat.current?.id === id) {
            invalidateFollow(); resetWeb(); switchComposer(null, true); show([], []); setError('');
          }
        }}
        onUnauthorized={(cause) => {
          if (!(cause instanceof DaemonError && cause.status === 401)) return false;
          onUnauthorized(cause);
          return true;
        }} />
    </WorkspaceDrawer>
  </KeyboardScreen>;
}
