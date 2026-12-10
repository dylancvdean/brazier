import { useEffect, useState } from 'react';
import { Alert, BackHandler, Pressable, ScrollView, Switch, Text, TextInput, View } from 'react-native';
import { DEVICE_ID, identityName, type HostIndex } from './hosts.ts';
import type { SavedHosts } from './storage.ts';
import { useTheme, type ThemePreference } from './theme.ts';
import { Action, barTextScale, dragDismiss, ErrorText, IconButton, KeyboardScreen, useStyles } from './ui.tsx';

const themes: { value: ThemePreference; label: string }[] = [
  { value: 'system', label: 'System' }, { value: 'dark', label: 'Dark' }, { value: 'light', label: 'Light' },
];

export function hostLabel(index: HostIndex, id: string, origin: string): string {
  return index.hosts.find((host) => host.id === id)?.name || new URL(origin).host;
}

export function Settings({ saved, theme, toolRounds, completionNotifications = true, error, onTheme, onToolRounds, onCompletionNotifications, onSelect, onRename, onRemove, onAdd, onModels, onHostModels, onKnowledge, onMemory, onUsers, onLicenses, onClose }: {
  saved: SavedHosts; theme: ThemePreference; error: string;
  /** Set on the owner's phone when it may manage the host in use. */
  onUsers?: () => void;
  /** Most rounds of tool calls a reply written on this device may take; unset for no limit. */
  toolRounds: number | undefined; onToolRounds: (rounds: number | undefined) => void;
  /** Whether background completion notifications are enabled. */
  completionNotifications?: boolean;
  onCompletionNotifications?: (enabled: boolean) => void;
  onTheme: (theme: ThemePreference) => void; onSelect: (id: string) => void;
  onRename: (id: string, name: string) => void; onRemove: (id: string) => void;
  onAdd: () => void; onModels: () => void; onHostModels: () => void; onKnowledge: () => void; onMemory: () => void; onLicenses: () => void; onClose?: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);

  // Back leaves a rename before it leaves Settings.
  const editing = renaming !== null;
  useEffect(() => {
    if (!editing) return undefined;
    const listener = BackHandler.addEventListener('hardwareBackPress', () => { setRenaming(null); return true; });
    return () => listener.remove();
  }, [editing]);

  return <KeyboardScreen>
    <View style={styles.topBar}>
      {onClose ? <IconButton glyph="‹" label="Back" onPress={onClose} /> : null}
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale}
        style={[styles.topTitle, !onClose && { paddingLeft: 10 }]}>Settings</Text>
    </View>
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {error ? <ErrorText message={error} /> : null}
      <Text accessibilityRole="header" style={styles.section}>Appearance</Text>
      <View accessibilityRole="radiogroup" accessibilityLabel="Appearance" style={styles.segment}>
        {themes.map(({ value, label }) => <Pressable key={value} accessibilityRole="radio"
          accessibilityState={{ checked: theme === value }}
          style={[styles.segmentItem, theme === value && styles.segmentOn]} onPress={() => onTheme(value)}>
          <Text style={[styles.segmentText, theme === value && styles.segmentTextOn]}>{label}</Text>
        </Pressable>)}
      </View>

      <Text accessibilityRole="header" style={styles.section}>Notifications</Text>
      <View style={styles.card}>
        <View style={[styles.row, { justifyContent: 'space-between' }]}>
          <View style={styles.flex}>
            <Text style={styles.body}>Completion alerts</Text>
            <Text style={styles.listMeta}>Notify when a chat reply, generation, or Zot turn finishes in the background.</Text>
          </View>
          <Switch
            accessibilityLabel="Completion alerts"
            value={completionNotifications}
            onValueChange={(next) => onCompletionNotifications?.(next)}
            trackColor={{ false: palette.line, true: palette.accent }}
          />
        </View>
      </View>

      <Text accessibilityRole="header" style={styles.section}>Knowledge bases</Text>
      <View style={styles.card}>
        <Text style={styles.body}>Wikipedia</Text>
        <Text style={styles.listMeta}>Text-only archives for offline lookup in chat and the agent.</Text>
        <Action label="Manage archives" quiet onPress={onKnowledge} />
      </View>

      <Text accessibilityRole="header" style={styles.section}>Memory</Text>
      <View style={styles.card}>
        <Text style={styles.body}>What your host remembers</Text>
        <Text style={styles.listMeta}>Facts saved from past conversations, used in chats with a paired host.</Text>
        <Action label="View memories" quiet onPress={onMemory} />
      </View>

      <Text accessibilityRole="header" style={styles.section}>Tool rounds</Text>
      <View style={styles.card}>
        <Text style={styles.body}>Round limit on this device</Text>
        <Text style={styles.listMeta}>How many times a model on this phone may call tools in one reply. Empty for no limit. A host has its own setting.</Text>
        <TextInput accessibilityLabel="Tool round limit" style={styles.input} keyboardType="number-pad" maxLength={3}
          value={toolRounds ? String(toolRounds) : ''} placeholder="No limit" placeholderTextColor={palette.muted}
          keyboardAppearance={palette.dark ? 'dark' : 'light'} returnKeyType="done"
          onChangeText={(text) => { const rounds = Number.parseInt(text, 10); onToolRounds(rounds > 0 ? rounds : undefined); }} />
      </View>

      <Text accessibilityRole="header" style={styles.section}>Hosts</Text>
      <View style={[styles.card, saved.index.active === DEVICE_ID && { borderColor: palette.accent }]}>
        <Text style={styles.body}>This device{saved.index.active === DEVICE_ID ? '  ·  In use' : ''}</Text>
        <Text style={styles.listMeta}>Models run on this phone, with no host needed.</Text>
        <View style={styles.row}>
          {saved.index.active !== DEVICE_ID ? <Action label="Use this device" onPress={() => onSelect(DEVICE_ID)} /> : null}
          <Action label="Models" quiet onPress={onModels} />
        </View>
      </View>
      {saved.index.hosts.map(({ id, user, renamed }) => {
        const credential = saved.credentials[id];
        if (!credential) return null;
        const active = saved.index.active === id;
        const label = hostLabel(saved.index, id, credential.origin);
        return <View key={id} style={[styles.card, active && { borderColor: palette.accent }]}>
          {renaming?.id === id ? <>
            <TextInput accessibilityLabel="Host name" autoFocus selectTextOnFocus style={styles.input} value={renaming.name}
              placeholder="Host name" placeholderTextColor={palette.muted} keyboardAppearance={palette.dark ? 'dark' : 'light'}
              returnKeyType="done" maxLength={60} onChangeText={(name) => setRenaming({ id, name })}
              onSubmitEditing={() => { if (renaming.name.trim()) { onRename(id, renaming.name); setRenaming(null); } }} />
            <View style={styles.row}>
              <Action label="Save" disabled={!renaming.name.trim()} onPress={() => {
                onRename(id, renaming.name); setRenaming(null);
              }} />
              {renamed ? <Action label="Use host’s name" quiet onPress={() => { onRename(id, ''); setRenaming(null); }} /> : null}
              <Action label="Cancel" quiet onPress={() => setRenaming(null)} />
            </View>
          </> : <>
            <Text style={styles.body}>{label}{active ? '  ·  In use' : ''}</Text>
            <Text selectable style={styles.listMeta}>{credential.origin}</Text>
            {identityName(user) ? <Text style={styles.listMeta}>
              Signed in as {user?.name}{user?.role === 'admin' ? '  ·  Owner' : ''}</Text> : null}
            <View style={styles.row}>
              {active ? <Action label="Models" quiet onPress={onHostModels} />
                : <Action label="Use this host" onPress={() => onSelect(id)} />}
              <Action label="Rename" quiet onPress={() => setRenaming({ id, name: label })} />
              {active && onUsers ? <Action label="Users" quiet onPress={onUsers} /> : null}
              <Action label="Remove" danger onPress={() => Alert.alert(
                `Remove ${label}?`, 'This device forgets the host. Revoke the device on the host to end its access.',
                [{ text: 'Cancel', style: 'cancel' }, { text: 'Remove', style: 'destructive', onPress: () => onRemove(id) }],
              )} />
            </View>
          </>}
        </View>;
      })}
      <Action label={saved.index.hosts.length ? 'Pair another host' : 'Pair a host'} quiet onPress={onAdd} />

      <Text accessibilityRole="header" style={styles.section}>About</Text>
      <Action label="Open-source licences" quiet onPress={onLicenses} />
    </ScrollView>
  </KeyboardScreen>;
}
