import { Ellipsis, Pencil, Trash2 } from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { ActivityIndicator, Alert, Pressable, ScrollView, Text, View } from 'react-native';
import type { Conversation } from './api.ts';
import { conversationDay } from './conversationDates.ts';
import type { ChatBackend } from './local/engine.ts';
import { useTheme } from './theme.ts';
import { Action, dragDismiss, errorText, ErrorText, Group, IconButton, Row, Sheet, TextInput, useStyles } from './ui.tsx';

/**
 * The drawer's conversations: search by title or message text, open, rename and delete. The same for a host's
 * conversations and this device's.
 */
export function Conversations({ task, api, conversations, selectedId, disabled, loading, onOpen, onRenamed, onDeleted, onUnauthorized }: {
  task?: boolean;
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
  const [found, setFound] = useState<Conversation[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [menu, setMenu] = useState<Conversation | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [title, setTitle] = useState('');
  const [working, setWorking] = useState(false);
  const [error, setError] = useState('');
  const search = useRef(0);
  const words = query.trim();

  const fail = (cause: unknown) => { if (!onUnauthorized(cause)) setError(errorText(cause)); };

  // Searched after a pause in typing; a host is asked over the network.
  useEffect(() => {
    const run = search.current += 1;
    if (!words) { setFound(null); setSearching(false); return undefined; }
    setSearching(true);
    const timer = setTimeout(() => {
      api.conversations(words).then((result) => { if (search.current === run) { setFound(result); setError(''); } },
        (cause) => { if (search.current === run) fail(cause); })
        .finally(() => { if (search.current === run) setSearching(false); });
    }, 250);
    return () => clearTimeout(timer);
  }, [api, words]);

  const known = new Map(conversations.map((chat) => [chat.id, chat]));
  // Results show the titles as they are now, and nothing deleted since the search ran.
  const listed = found && words ? found.flatMap((chat) => known.get(chat.id) ?? []) : conversations;

  function closeMenu() { setMenu(null); setRenaming(false); setError(''); }

  async function rename(chat: Conversation) {
    if (!title.trim() || title.trim() === chat.title) { closeMenu(); return; }
    setWorking(true);
    try {
      onRenamed(await api.renameConversation(chat.id, title));
      closeMenu();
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
          api.deleteConversation(chat.id).then(() => { closeMenu(); onDeleted(chat.id); }, fail)
            .finally(() => setWorking(false));
        },
      },
    ], { cancelable: true });
  }

  const openMenu = (chat: Conversation) => { setError(''); setRenaming(false); setTitle(chat.title); setMenu(chat); };
  const noun = task ? 'task' : 'conversation';

  return <View style={styles.flex}>
    {conversations.length ? <View style={{ paddingHorizontal: 12, paddingTop: 8, paddingBottom: 4 }}>
      <TextInput accessibilityLabel={`Search ${noun}s`} style={[styles.input, { minHeight: 40, paddingVertical: 8 }]} value={query} onChangeText={setQuery}
        placeholder="Search" autoCapitalize="none"
        autoCorrect={false} clearButtonMode="while-editing" returnKeyType="search" />
    </View> : null}
    <ScrollView style={styles.flex} contentContainerStyle={{ paddingHorizontal: 12, paddingBottom: 12 }} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {loading || searching ? <ActivityIndicator style={{ padding: 8 }} color={palette.accent} /> : null}
      {error && !menu ? <ErrorText message={error} style={{ marginVertical: 10 }} /> : null}
      {!listed.length && !loading && !searching ? <Text style={[styles.listMeta, { paddingHorizontal: 12, paddingVertical: 14 }]}>
        {words ? 'Nothing matches.' : `Your ${noun}s will be listed here.`}</Text> : null}
      {listed.map((chat, index) => {
        const day = conversationDay(chat.updated_at);
        const heading = day && (index === 0 || day !== conversationDay(listed[index - 1]!.updated_at));
        return <View key={chat.id}>
          {heading ? <Text style={[styles.label, { paddingHorizontal: 12, paddingTop: index ? 16 : 10, paddingBottom: 4 }]}>{day}</Text> : null}
          <Pressable accessibilityRole="button" accessibilityState={{ selected: chat.id === selectedId, disabled: !!disabled }} disabled={disabled}
            onPress={() => onOpen(chat)} onLongPress={() => openMenu(chat)}
            style={({ pressed }) => [{ flexDirection: 'row', alignItems: 'center', minHeight: 44, paddingLeft: 12, borderRadius: 13 },
              chat.id === selectedId || pressed ? styles.raisedCard : null, disabled && styles.disabled]}>
            <Text numberOfLines={1} style={[styles.listText, chat.id === selectedId && { fontWeight: '600' }]}>{chat.title}</Text>
            <IconButton icon={Ellipsis} size={17} color={palette.muted} label={`Rename or delete ${chat.title}`} disabled={disabled} onPress={() => openMenu(chat)} />
          </Pressable>
        </View>;
      })}
    </ScrollView>
    <Sheet title={renaming ? 'Rename chat' : menu?.title ?? ''} visible={!!menu} onClose={closeMenu}>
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
