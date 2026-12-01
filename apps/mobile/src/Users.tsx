import { useCallback, useEffect, useState } from 'react';
import { Alert, ScrollView, Switch, Text, TextInput, View } from 'react-native';
import type { ManagedUser } from './api.ts';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, ErrorText, errorText, IconButton, useStyles } from './ui.tsx';

export type UsersClient = {
  users(): Promise<{ data: ManagedUser[]; agent_access_warning?: string }>;
  createUser(name: string): Promise<ManagedUser>;
  updateUser(id: string, change: { name?: string; agent_allowed?: boolean }): Promise<ManagedUser>;
  removeUser(id: string): Promise<void>;
};

const devices = (count: number) => count === 1 ? '1 device' : `${count} devices`;

/** The host's users, for its owner: add, rename, allow Agent, remove. Devices are invited from the host. */
export function Users({ client, hostName, onChanged, onClose }: {
  /** Null unless this phone is the owner's and may manage the host. */
  client: UsersClient | null; hostName: string; onChanged: () => void; onClose: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [users, setUsers] = useState<ManagedUser[] | null>(null);
  const [warning, setWarning] = useState('');
  const [error, setError] = useState('');
  const [name, setName] = useState('');
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    if (!client) return;
    const listed = await client.users();
    setUsers(listed.data);
    setWarning(listed.agent_access_warning ?? '');
  }, [client]);

  useEffect(() => {
    setUsers(null);
    load().then(() => setError(''), (cause: unknown) => setError(errorText(cause)));
  }, [load]);

  /** Runs one change, then shows the host's list again so the screen never guesses its state. */
  const change = (work: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true);
    work().then(load).then(() => { setError(''); onChanged(); }, (cause: unknown) => setError(errorText(cause)))
      .finally(() => setBusy(false));
  };

  const add = () => {
    const trimmed = name.trim();
    if (!client || !trimmed) return;
    change(async () => { await client.createUser(trimmed); setName(''); });
  };

  const allowAgent = (user: ManagedUser, allowed: boolean) => {
    if (!client) return;
    const apply = () => change(() => client.updateUser(user.id, { agent_allowed: allowed }));
    if (!allowed) { apply(); return; }
    Alert.alert(`Allow Agent for ${user.name}?`, warning || 'Agent tasks can read and change files and run commands on this host.', [
      { text: 'Cancel', style: 'cancel' }, { text: 'Allow', style: 'destructive', onPress: apply },
    ]);
  };

  const remove = (user: ManagedUser) => Alert.alert(`Remove ${user.name}?`,
    `${user.device_count === 0 ? 'Their' : user.device_count === 1 ? 'Their device stops working at once, and their'
      : `Their ${user.device_count} devices stop working at once, and their`} conversations, memories, generations and files on ${hostName} are deleted. This cannot be undone.`, [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Remove', style: 'destructive', onPress: () => { if (client) change(() => client.removeUser(user.id)); } },
    ]);

  return <View style={styles.container}>
    <View style={styles.topBar}>
      <IconButton glyph="‹" label="Back" onPress={onClose} />
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale} style={styles.topTitle}>Users</Text>
    </View>
    {!client ? <View style={styles.panel}>
      <Text style={styles.body}>Users are managed by the owner of {hostName}, from a device with host management access.</Text>
    </View> : <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled">
      <Text style={styles.listMeta}>People who use {hostName}. Each has their own conversations, files and memories;
        models and settings are shared. To add a device for someone, create an invite for them on the host in
        Manage → Connections.</Text>
      {error ? <ErrorText message={error} /> : null}
      {users === null && !error ? <Busy inline label="Loading users…" /> : null}
      {users?.map((user) => <View key={user.id} style={styles.card}>
        {renaming?.id === user.id ? <>
          <TextInput accessibilityLabel="User name" autoFocus selectTextOnFocus style={styles.input} value={renaming.name}
            placeholder="Name" placeholderTextColor={palette.muted} keyboardAppearance={palette.dark ? 'dark' : 'light'}
            maxLength={60} onChangeText={(next) => setRenaming({ id: user.id, name: next })} />
          <View style={styles.row}>
            <Action label="Save" disabled={busy || !renaming.name.trim()} onPress={() => {
              const next = renaming.name.trim();
              setRenaming(null);
              if (client && next !== user.name) change(() => client.updateUser(user.id, { name: next }));
            }} />
            <Action label="Cancel" quiet onPress={() => setRenaming(null)} />
          </View>
        </> : <>
          <Text style={styles.body}>{user.name}{user.role === 'admin' ? '  ·  Owner (you)' : ''}</Text>
          <Text style={styles.listMeta}>{devices(user.device_count)}</Text>
          {user.role === 'admin' ? null : <View style={[styles.row, { alignItems: 'center', justifyContent: 'space-between' }]}>
            <Text style={[styles.listMeta, { flex: 1 }]}>Agent and Computer Use</Text>
            <Switch accessibilityLabel={`Agent for ${user.name}`} value={user.agent_allowed} disabled={busy}
              onValueChange={(allowed) => allowAgent(user, allowed)} trackColor={{ true: palette.accent }} />
          </View>}
          <View style={styles.row}>
            <Action label="Rename" quiet disabled={busy} onPress={() => setRenaming({ id: user.id, name: user.name })} />
            {user.role === 'admin' ? null : <Action label="Remove" danger disabled={busy} onPress={() => remove(user)} />}
          </View>
        </>}
      </View>)}
      {users ? <View style={styles.card}>
        <Text style={styles.body}>Add a user</Text>
        <TextInput accessibilityLabel="New user name" style={styles.input} value={name} placeholder="Name"
          placeholderTextColor={palette.muted} keyboardAppearance={palette.dark ? 'dark' : 'light'} maxLength={60}
          returnKeyType="done" onChangeText={setName} onSubmitEditing={add} />
        <Action label="Add user" disabled={busy || !name.trim()} onPress={add} />
      </View> : null}
    </ScrollView>}
  </View>;
}
