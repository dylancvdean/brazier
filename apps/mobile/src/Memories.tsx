import { useEffect, useState } from 'react';
import { Alert, FlatList, Switch, Text, TextInput, View } from 'react-native';
import { DaemonError } from './api.ts';
import type { Memory, MemoryPreference } from './memories.ts';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, ErrorText, errorText, IconButton, useStyles } from './ui.tsx';

export type MemoryClient = {
  memories(query?: string, limit?: number): Promise<Memory[]>;
  removeMemory(id: string): Promise<void>;
  memoryPreference(): Promise<MemoryPreference>;
  setMemoryEnabled(enabled: boolean): Promise<MemoryPreference>;
};

/** What a paired host remembers about the user. The desktop app saves and tidies memories; here they are read and forgotten. */
export function Memories({ client, onDevice, hostName, onClose }: {
  /** Null on this device, and until the host has proved its identity: the paired key is not sent before that. */
  client: MemoryClient | null; onDevice: boolean; hostName: string; onClose: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [memories, setMemories] = useState<Memory[] | null>(null);
  const [query, setQuery] = useState('');
  const [error, setError] = useState('');
  // Null until the host has said whether this user's memory is on; the switch is not shown before then.
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    setEnabled(null);
    if (!client) return;
    let current = true;
    // A host too old to say leaves the switch out; the list below explains itself.
    client.memoryPreference().then((preference) => { if (current) setEnabled(preference.enabled); }, () => undefined);
    return () => { current = false; };
  }, [client]);

  const toggle = (next: boolean) => {
    if (!client || saving) return;
    setSaving(true);
    setEnabled(next);
    client.setMemoryEnabled(next).then((preference) => { setEnabled(preference.enabled); setError(''); })
      .catch((cause: unknown) => { setEnabled(!next); setError(errorText(cause)); })
      .finally(() => setSaving(false));
  };

  useEffect(() => {
    if (!client) return;
    let current = true;
    // Typing searches the host; wait for a pause so each letter is not a request.
    const timer = setTimeout(() => {
      client.memories(query.trim() || undefined).then((found) => { if (current) { setMemories(found); setError(''); } })
        .catch((cause: unknown) => {
          if (current) setError(cause instanceof DaemonError && cause.status === 404
            ? `${hostName} runs an older Brazier without memory. Update it to use memories here.` : errorText(cause));
        });
    }, query ? 250 : 0);
    return () => { current = false; clearTimeout(timer); };
  }, [client, hostName, query]);

  const forget = (memory: Memory) => Alert.alert('Forget this memory?', memory.text, [
    { text: 'Cancel', style: 'cancel' },
    { text: 'Forget', style: 'destructive', onPress: () => {
      client?.removeMemory(memory.id)
        .then(() => setMemories((shown) => shown?.filter(({ id }) => id !== memory.id) ?? null))
        .catch((cause: unknown) => setError(errorText(cause)));
    } },
  ]);

  return <View style={styles.container}>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back" onPress={onClose} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>Memory</Text>
    </View>
    {!client ? <View style={styles.panel}>
      <Text style={styles.body}>{onDevice ? 'Memory is kept by a host. Chats on this device do not use it.'
        : `Memories are shown once ${hostName} is connected.`}</Text>
    </View> : <FlatList data={memories ?? []} keyExtractor={({ id }) => id} contentContainerStyle={styles.panel}
      keyboardShouldPersistTaps="handled"
      ListHeaderComponent={<View style={{ gap: 10 }}>
        <Text style={styles.listMeta}>What {hostName} remembers about you. {enabled === false
          ? 'Memory is off, so chats do not use these.'
          : 'Chats from this phone use these memories; new ones are saved from the desktop app.'}</Text>
        {enabled === null ? null : <View style={[styles.card, styles.row, { alignItems: 'center', justifyContent: 'space-between' }]}>
          <View style={{ flex: 1 }}>
            <Text style={styles.body}>Use memory in my chats</Text>
            <Text style={styles.listMeta}>{enabled ? 'On for you on this host, on every device you use.'
              : 'Off. Nothing below is used in your chats, and nothing new is saved.'}</Text>
          </View>
          <Switch accessibilityLabel="Use memory in my chats" value={enabled} disabled={saving} onValueChange={toggle}
            trackColor={{ true: palette.accent }} />
        </View>}
        <TextInput accessibilityLabel="Search memories" placeholder="Search memories" placeholderTextColor={palette.muted}
          autoCapitalize="none" autoCorrect={false} style={styles.input} value={query} onChangeText={setQuery} />
        {error ? <ErrorText message={error} /> : null}
        {memories === null && !error ? <Busy inline label="Loading memories…" /> : null}
      </View>}
      ListEmptyComponent={memories ? <Text style={styles.body}>
        {query.trim() ? 'No memories match.' : 'Nothing remembered yet.'}</Text> : null}
      renderItem={({ item }) => <View style={styles.card}>
        <Text selectable style={styles.body}>{item.text}</Text>
        <Text style={styles.listMeta}>{[item.pinned ? 'Pinned' : '', item.kind ?? '', item.updated_at?.slice(0, 10) ?? '']
          .filter(Boolean).join('  ·  ')}</Text>
        <Action label="Forget" quiet danger onPress={() => forget(item)} />
      </View>} />}
  </View>;
}
