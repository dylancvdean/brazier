import { Ellipsis, Pencil, Trash2, X } from 'lucide-react-native';
import { useEffect, useMemo, useRef, useState } from 'react';
import { ActivityIndicator, Alert, FlatList, Pressable, Text, View } from 'react-native';
import type { Conversation } from './api.ts';
import { conversationMatches, scheduleConversationSearch } from './search.ts';
import { conversationDay } from './conversationDates.ts';
import type { ChatBackend } from './local/engine.ts';
import { useTheme } from './theme.ts';
import { Action, dragDismiss, errorText, ErrorText, Group, IconButton, Row, Sheet, TextInput, useStyles } from './ui.tsx';

/**
 * The drawer's conversations: search by title or message text, open, rename and delete. The same for a host's
 * conversations and this device's.
 */
export function Conversations({ open, task, api, conversations, selectedId, disabled, loading, onOpen, onRenamed, onDeleted, onRefreshed, onUnauthorized }: {
  open: boolean; task?: boolean;
  onRefreshed: (chats: Conversation[]) => void;
  api: Pick<ChatBackend, 'conversations' | 'renameConversation' | 'deleteConversation'>;
  /** Everything saved, newest first; what is listed when nothing is searched for. */
  conversations: readonly Conversation[]; selectedId?: string; disabled?: boolean; loading?: boolean;
  onOpen: (conversation: Conversation) => void; onRenamed: (conversation: Conversation) => void;
  onDeleted: (id: string) => void;
  /** Returns true when it handled the error (the host no longer accepts this phone). */
  onUnauthorized: (error: unknown) => boolean;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [query, setQuery] = useState('');
  const [refreshError, setRefreshError] = useState('');
  const [refreshing, setRefreshing] = useState(false);
  const [reload, setReload] = useState(0);
  const refresh = useRef<AbortController | null>(null);
  const [result, setResult] = useState<{ query: string; ids?: Set<string>; error?: string } | null>(null);
  const [retry, setRetry] = useState(0);
  const pending = useRef<ReturnType<typeof scheduleConversationSearch> | null>(null);
  const list = useRef<FlatList<Conversation>>(null);
  const [menu, setMenu] = useState<Conversation | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [title, setTitle] = useState('');
  const [working, setWorking] = useState(false);
  const [error, setError] = useState('');
  const unauthorized = useRef(onUnauthorized);
  unauthorized.current = onUnauthorized;
  const words = query.trim();

  const fail = (cause: unknown) => { if (!onUnauthorized(cause)) setError(errorText(cause)); };

  // A different device may have saved a chat since the last open. Keep cached
  // rows usable, and never let an older read undo a successful edit or delete.
  useEffect(() => {
    if (!open || loading) return;
    const controller = new AbortController();
    refresh.current = controller;
    const { signal } = controller;
    setRefreshError('');
    setRefreshing(true);
    void api.conversations('', signal).then((chats) => {
      if (!signal.aborted) onRefreshed(chats);
    }, (cause) => {
      if (!signal.aborted && !unauthorized.current(cause)) setRefreshError(errorText(cause));
    }).finally(() => { if (!signal.aborted) setRefreshing(false); });
    return () => { controller.abort(); refresh.current = null; };
  }, [api, open, loading, reload, onRefreshed]);

  function changed() {
    refresh.current?.abort();
    setRefreshing(false);
    closeMenu();
  }

  useEffect(() => {
    list.current?.scrollToOffset({ offset: 0, animated: false });
    setResult(null);
    if (!open || !words) return;
    const search = scheduleConversationSearch(api, words,
      (ids) => setResult({ query: words, ids }),
      (cause) => {
        if (!unauthorized.current(cause)) setResult({ query: words, error: errorText(cause) });
      });
    pending.current = search;
    return () => { search.cancel(); pending.current = null; };
  }, [api, open, words, retry]);

  const current = result?.query === words ? result : null;
  const searching = !!words && !current;
  const listed = useMemo(() => conversationMatches(conversations, words, current?.ids), [conversations, words, current?.ids]);

  function submitSearch() {
    if (current?.error) setRetry((attempt) => attempt + 1);
    else void pending.current?.submit();
  }

  function closeMenu() { setMenu(null); setRenaming(false); setError(''); }

  async function rename(chat: Conversation) {
    if (working) return;
    if (!title.trim() || title.trim() === chat.title) { closeMenu(); return; }
    setWorking(true);
    try {
      const renamed = await api.renameConversation(chat.id, title.trim());
      changed();
      onRenamed(renamed);
      if (words) setRetry((attempt) => attempt + 1);
    } catch (cause) {
      fail(cause);
    } finally {
      setWorking(false);
    }
  }

  function remove(chat: Conversation) {
    Alert.alert(task ? 'Delete this task?' : 'Delete this conversation?',
      `“${chat.title}” and its ${task ? 'messages and workspace files' : 'messages'} are deleted. This cannot be undone.`, [
      { text: 'Cancel', style: 'cancel' },
      {
        text: 'Delete', style: 'destructive', onPress: () => {
          setWorking(true);
          api.deleteConversation(chat.id).then(() => { changed(); onDeleted(chat.id); }, fail)
            .finally(() => setWorking(false));
        },
      },
    ], { cancelable: true });
  }

  const openMenu = (chat: Conversation) => { setError(''); setRenaming(false); setTitle(chat.title); setMenu(chat); };
  const noun = task ? 'task' : 'conversation';
  const waiting = loading || searching || (!words && refreshing && !conversations.length);
  const issue = words ? current?.error : refreshError;

  return <View style={styles.flex}>
    {conversations.length || query ? <View style={[styles.inline, { paddingHorizontal: 12, paddingTop: 8, paddingBottom: 4 }]}>
      <TextInput accessibilityLabel={`Search ${noun}s`} style={[styles.input, styles.flex, { minHeight: 40, paddingVertical: 8 }]}
        value={query} onChangeText={setQuery} placeholder={`Search ${noun}s`} autoCapitalize="none"
        autoCorrect={false} returnKeyType="search" onSubmitEditing={submitSearch} />
      {query ? <IconButton icon={X} size={17} label="Clear search" onPress={() => setQuery('')} /> : null}
    </View> : null}
    <FlatList ref={list} data={listed} keyExtractor={({ id }) => id}
      style={styles.flex} contentContainerStyle={{ paddingHorizontal: 12, paddingBottom: 12 }}
      keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}
      ListHeaderComponent={waiting ? <ActivityIndicator style={{ padding: 8 }} color={palette.accent} />
        : issue ? <View style={{ marginVertical: 10, gap: 6 }}>
          <ErrorText message={issue} />
          <Action label={words ? 'Retry search' : 'Retry'} small quiet
            onPress={words ? submitSearch : () => setReload((attempt) => attempt + 1)} />
        </View> : null}
      ListEmptyComponent={!waiting && !issue ? <Text style={[styles.listMeta, { paddingHorizontal: 12, paddingVertical: 14 }]}>
        {words ? 'Nothing matches.' : `Your ${noun}s will be listed here.`}</Text> : null}
      renderItem={({ item: chat, index }) => {
        const day = conversationDay(chat.updated_at);
        const heading = day && (index === 0 || day !== conversationDay(listed[index - 1]!.updated_at));
        return <View>
          {heading ? <Text style={[styles.label, { paddingHorizontal: 12, paddingTop: index ? 16 : 10, paddingBottom: 4 }]}>{day}</Text> : null}
          <Pressable accessibilityRole="button" accessibilityState={{ selected: chat.id === selectedId, disabled: !!disabled }} disabled={disabled}
            onPress={() => onOpen(chat)} onLongPress={() => openMenu(chat)}
            style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', minHeight: 44, paddingLeft: 12, borderRadius: 13 },
              chat.id === selectedId || pressed ? styles.raisedCard : null, disabled && styles.disabled]}>
            <Text numberOfLines={1} style={[styles.listText, chat.id === selectedId && { fontWeight: '600' }]}>{chat.title}</Text>
            <IconButton icon={Ellipsis} size={17} color={palette.muted} label={`Rename or delete ${chat.title}`} disabled={disabled} onPress={() => openMenu(chat)} />
          </Pressable>
        </View>;
      }} />
    <Sheet title={renaming ? (task ? 'Rename task' : 'Rename chat') : menu?.title ?? ''} visible={!!menu} onClose={closeMenu}>
      <View style={{ paddingHorizontal: 16, gap: 12 }}>
        {error ? <ErrorText message={error} /> : null}
        {menu && renaming ? <>
          <TextInput accessibilityLabel="Title" style={styles.input} value={title}
            onChangeText={setTitle} autoFocus selectTextOnFocus maxLength={72} returnKeyType="done"
            editable={!working} onSubmitEditing={() => void rename(menu)} />
          <Action label={working ? 'Saving…' : 'Save'} disabled={working || !title.trim()} onPress={() => void rename(menu)} />
        </> : <Group>
          <Row icon={Pencil} title="Rename" disabled={working} trailing={<View />} onPress={() => setRenaming(true)} />
          <Row icon={Trash2} title={working ? 'Deleting…' : 'Delete'} danger disabled={working} onPress={() => { if (menu) remove(menu); }} />
        </Group>}
      </View>
    </Sheet>
  </View>;
}
