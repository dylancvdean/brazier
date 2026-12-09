import { useCallback, useEffect, useState } from 'react';
import { Alert, ScrollView, Share, Switch, Text, TextInput, View } from 'react-native';
import type { PairingScope } from '../../../packages/pairing/src/invite.ts';
import type { ManagedUser, PairingWarning } from './api.ts';
import { agentBlock, inviteScopes, inviteText, type CreatedPairing, type InviteHost } from './invites.ts';
import { useTheme } from './theme.ts';
import { Action, barTextScale, Busy, ErrorText, errorText, IconButton, useStyles } from './ui.tsx';

export type UsersClient = {
  users(): Promise<{ data: ManagedUser[]; agent_access_warning?: string }>;
  createUser(name: string): Promise<ManagedUser>;
  updateUser(id: string, change: { name?: string; agent_allowed?: boolean; remote_computer_use?: boolean }): Promise<ManagedUser>;
  removeUser(id: string): Promise<void>;
  createPairing(userId: string, clientName: string, scopes: PairingScope[]): Promise<CreatedPairing & { warnings: PairingWarning[] }>;
  cancelPairing(id: string): Promise<void>;
};

/** An invitation being filled in for a user, or the one the host just issued. */
type Inviting = {
  userId: string; device: string; agent: boolean; management: boolean;
  created?: CreatedPairing & { warnings: PairingWarning[] };
};

const devices = (count: number) => count === 1 ? '1 device' : `${count} devices`;

/** The host's users, for its owner: add, rename, allow Agent, remove, and invite a device for one of them. */
export function Users({ client, hostName, invite, onChanged, onClose }: {
  /** How a device invited from this phone reaches the host, and what this phone may grant. */
  invite: InviteHost | null;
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
  const [inviting, setInviting] = useState<Inviting | null>(null);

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

  const createInvite = (user: ManagedUser) => {
    if (!client || !invite || !inviting || busy) return;
    const { device, agent, management } = inviting;
    setBusy(true);
    client.createPairing(user.id, device.trim(), inviteScopes(user, invite, { agent, management }))
      .then((created) => { setError(''); setInviting((current) => current?.userId === user.id ? { ...current, created } : current); },
        (cause: unknown) => setError(errorText(cause)))
      .finally(() => setBusy(false));
  };

  /** Closes the invitation; one that was issued and not yet used is cancelled so it cannot be claimed later. */
  const closeInvite = () => {
    const id = inviting?.created?.pairing.id;
    if (!client || !id || busy) return;
    setBusy(true);
    // The invitation stays on screen until the host confirms it is gone, since it still works until then.
    client.cancelPairing(id).then(() => { setError(''); setInviting(null); return load(); },
      (cause: unknown) => setError(`The invitation was not cancelled and still works until it expires. ${errorText(cause)}`))
      .catch(() => undefined).finally(() => setBusy(false));
  };

  const expiresAt = inviting?.created?.pairing.expires_at;
  const [expired, setExpired] = useState(false);
  useEffect(() => {
    setExpired(false);
    if (expiresAt === undefined) return;
    const timer = setTimeout(() => setExpired(true), Math.max(0, expiresAt * 1000 - Date.now()));
    return () => clearTimeout(timer);
  }, [expiresAt]);

  const inviteCard = (user: ManagedUser) => {
    if (!invite || inviting?.userId !== user.id) return null;
    const { created } = inviting;
    if (created && expired) {
      return <View style={{ gap: 10 }}>
        <Text style={styles.body}>Invitation for {user.name}</Text>
        <Text style={styles.listMeta}>This invitation expired without being used. Create a new one when the device is ready.</Text>
        <View style={styles.row}>
          <Action label="New invite" onPress={() => setInviting({ ...inviting, created: undefined })} />
          <Action label="Done" quiet onPress={() => setInviting(null)} />
        </View>
      </View>;
    }
    if (created) {
      const text = inviteText(invite, created);
      return <View style={{ gap: 10 }}>
        <Text style={styles.body}>Invitation for {user.name}</Text>
        <Text style={styles.listMeta}>Valid for five minutes, for one device. On the new device, open Brazier and paste
          it where it asks for a pairing invite. Share it only with {user.role === 'admin' ? 'your own device' : user.name}:
          {' '}whoever uses it joins {hostName} as {user.name}.</Text>
        {created.warnings.map((item) => <Text key={item.code} accessibilityRole="alert" style={styles.listMeta}>{item.message}</Text>)}
        <Text selectable accessibilityLabel="Pairing invite" style={[styles.input, styles.listMeta]}>{text}</Text>
        <View style={styles.row}>
          <Action label="Share invite" onPress={() => void Share.share({ message: text }).catch(() => undefined)} />
          <Action label="Done" quiet onPress={() => { setInviting(null); void load().catch(() => undefined); }} />
          <Action label="Cancel invite" danger disabled={busy} onPress={closeInvite} />
        </View>
      </View>;
    }
    const blocked = agentBlock(user, invite);
    const toggle = (label: string, detail: string, value: boolean, disabled: boolean, set: (next: boolean) => void) =>
      <View style={[styles.row, { alignItems: 'center', justifyContent: 'space-between' }]}>
        <View style={{ flex: 1 }}>
          <Text style={styles.body}>{label}</Text>
          <Text style={styles.listMeta}>{detail}</Text>
        </View>
        <Switch accessibilityLabel={label} value={value} disabled={busy || disabled} onValueChange={set}
          trackColor={{ true: palette.accent }} />
      </View>;
    return <View style={{ gap: 10 }}>
      <Text style={styles.body}>Invite a device for {user.name}</Text>
      <TextInput accessibilityLabel="Device name (optional)" style={styles.input} value={inviting.device} placeholder="Device name (optional)"
        placeholderTextColor={palette.muted} keyboardAppearance={palette.dark ? 'dark' : 'light'} maxLength={60}
        onChangeText={(device) => setInviting({ ...inviting, device })} />
      <Text style={styles.listMeta}>Leave the name blank to use the device’s system name. The device can chat and generate with {hostName}’s models as {user.name}.</Text>
      {toggle('Agent and Computer Use', blocked || 'Run tasks that read and change files and run commands on the host.',
        inviting.agent && !blocked, !!blocked, (agent) => setInviting({ ...inviting, agent }))}
      {inviting.agent && !blocked && user.role === 'member' && warning
        ? <Text accessibilityRole="alert" style={styles.listMeta}>{warning}</Text> : null}
      {toggle('Manage the host', 'Install and remove models and change the host’s shared settings.',
        inviting.management, false, (management) => setInviting({ ...inviting, management }))}
      <View style={styles.row}>
        <Action label="Create invite" disabled={busy} onPress={() => createInvite(user)} />
        <Action label="Cancel" quiet onPress={() => setInviting(null)} />
      </View>
    </View>;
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
        models and settings are shared. Invite a device for someone here, or on the host in Manage → Connections.</Text>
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
        </> : inviting?.userId === user.id && invite ? inviteCard(user) : <>
          <Text style={styles.body}>{user.name}{user.role === 'admin' ? '  ·  Owner (you)' : ''}</Text>
          <Text style={styles.listMeta}>{devices(user.device_count)}</Text>
          {user.role === 'admin' ? null : <View style={[styles.row, { alignItems: 'center', justifyContent: 'space-between' }]}>
            <Text style={[styles.listMeta, { flex: 1 }]}>Agent</Text>
            <Switch accessibilityLabel={`Agent for ${user.name}`} value={user.agent_allowed} disabled={busy}
              onValueChange={(allowed) => allowAgent(user, allowed)} trackColor={{ true: palette.accent }} />
          </View>}
          {user.remote_computer_use === undefined ? null : <View style={[styles.row, { alignItems: 'center', justifyContent: 'space-between' }]}>
            <Text style={[styles.listMeta, { flex: 1 }]}>Remote computer use</Text>
            <Switch accessibilityLabel={`Remote computer use for ${user.name}`} value={user.remote_computer_use === true}
              disabled={busy || (user.role !== 'admin' && !user.agent_allowed && !user.remote_computer_use)}
              onValueChange={(allowed) => { if (client) change(() => client.updateUser(user.id, { remote_computer_use: allowed })); }}
              trackColor={{ true: palette.accent }} />
          </View>}
          <View style={styles.row}>
            {invite ? <Action label="Invite a device" quiet disabled={busy || !!inviting?.created}
              onPress={() => setInviting({ userId: user.id, device: '', agent: false, management: false })} /> : null}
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
