import { ChevronLeft } from 'lucide-react-native';
import { HostPreferences } from './HostPreferences.tsx';
import { VoiceButton, type VoiceHost } from './Voice.tsx';
import type { daemonClient } from './api.ts';
import { SettingSwitch, SettingDescription, SettingsCard, SettingsSection } from './SettingsUI.tsx';
import { useEffect, useState } from 'react';
import { Alert, BackHandler, Pressable, ScrollView, Text, View } from 'react-native';
import { DEVICE_ID, identityName, type HostIndex, type Preferences } from './hosts.ts';
import type { SavedHosts } from './storage.ts';
import { accentChoices, useTheme, type ThemePreference } from './theme.ts';
import { Action, barTextScale, dragDismiss, ErrorText, IconButton, KeyboardScreen, TextInput, useStyles } from './ui.tsx';

const themes: { value: ThemePreference; label: string }[] = [
  { value: 'system', label: 'System' }, { value: 'dark', label: 'Dark' }, { value: 'light', label: 'Light' },
];

export function hostLabel(index: HostIndex, id: string, origin: string): string {
  return index.hosts.find((host) => host.id === id)?.name || new URL(origin).host;
}

export function Settings({
  onAsr, hiddenModes = [], onHiddenModes, titles, onTitles, voiceHost, client, onDefaults, accent,
  onAccent, saved, theme, toolRounds, completionNotifications = true, error, onTheme, onToolRounds,
  onCompletionNotifications, onSelect, onRename, onRemove, onAdd, onModels, onHostModels, onKnowledge,
  onMemory, onUsers, onLicenses, onClose,
}: {
  onAsr: (value: Preferences['asr']) => void;
  hiddenModes?: string[]; onHiddenModes: (next: string[]) => void;
  titles?: Preferences['titles']; onTitles: (value: Preferences['titles']) => void;
  voiceHost?: VoiceHost; client?: ReturnType<typeof daemonClient>; onDefaults: () => void;
  accent?: string; onAccent: (id: string) => void;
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
      {onClose ? <IconButton icon={ChevronLeft} label="Back" onPress={onClose} /> : null}
      <Text accessibilityRole="header" numberOfLines={1} maxFontSizeMultiplier={barTextScale}
        style={[styles.topTitle, !onClose && { paddingLeft: 10 }]}>Settings</Text>
    </View>
    <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {error ? <ErrorText message={error} /> : null}
      <SettingsSection>Appearance</SettingsSection>
      <View accessibilityRole="radiogroup" accessibilityLabel="Appearance" style={styles.segment}>
        {themes.map(({ value, label }) => <Pressable key={value} accessibilityRole="radio"
          accessibilityState={{ checked: theme === value }}
          style={[styles.segmentItem, theme === value && styles.segmentOn]} onPress={() => onTheme(value)}>
          <Text style={[styles.segmentText, theme === value && styles.segmentTextOn]}>{label}</Text>
        </Pressable>)}
      </View>

      <Text style={styles.label}>Accent color</Text>
      <View style={styles.row}>
        {accentChoices.map(choice => <Pressable key={choice.id} accessibilityRole="radio" accessibilityLabel={choice.name}
          accessibilityState={{ checked: (accent ?? 'ember') === choice.id }} style={styles.iconButton} onPress={() => onAccent(choice.id)}>
          <View style={{ padding: 3, borderRadius: 16, borderWidth: 2,
            borderColor: (accent ?? 'ember') === choice.id ? palette.text : 'transparent' }}>
            <View style={{ width: 22, height: 22, borderRadius: 11, backgroundColor: palette.dark ? choice.dark : choice.light }} />
          </View>
        </Pressable>)}
      </View>
      {voiceHost ? <>
        <Text style={styles.label}>Automatic chat titles</Text>
        <Text style={styles.listMeta}>Ask the selected model for a title after the first reply. Incognito chats are excluded.</Text>
        <View style={styles.segment}>
          {(['always', 'fast', 'never'] as const).map(choice => <Pressable key={choice} accessibilityRole="radio"
            accessibilityState={{ checked: (titles ?? 'never') === choice }} style={[styles.segmentItem, (titles ?? 'never') === choice && styles.segmentOn]}
            onPress={() => onTitles(choice)}><Text style={styles.segmentText}>
              {choice === 'fast' ? '≥20 tok/s' : choice === 'always' ? 'Always' : 'Never'}
            </Text></Pressable>)}
        </View>
      </> : null}
      {voiceHost?.features.audio_interfaces?.batch_asr?.available && voiceHost.features.audio_interfaces.streaming_asr?.available ? <>
        <Text style={styles.label}>Preferred dictation engine</Text>
        <View style={styles.row}>
          <Action label="Batch" quiet={voiceHost.asr === 'streaming'} onPress={() => onAsr('batch')} />
          <Action label="Streaming" quiet={voiceHost.asr !== 'streaming'} onPress={() => onAsr('streaming')} />
        </View>
      </> : null}
      {voiceHost?.features.voice_enabled ? <VoiceButton mode="setup" host={voiceHost} insert={() => {}} /> : null}
      {client ? <HostPreferences client={client} onSaved={onDefaults} /> : voiceHost ?
        <Text style={styles.listMeta}>Changing host defaults requires host management access.</Text> : null}
      <SettingsSection>Workspace modes</SettingsSection>
      <SettingsCard>
        <Text style={styles.listMeta}>Choose shortcuts for this device. Chat is always available.</Text>
        {['Generate', 'Agent', ...(voiceHost ? ['Zots', 'Voice'] : [])].map(name =>
          <View key={name} style={styles.row}>
            <Text style={[styles.body, styles.flex]}>{name}</Text>
            <SettingSwitch accessibilityLabel={'Show ' + name} value={!hiddenModes.includes(name)}
              onValueChange={on => onHiddenModes(on ? hiddenModes.filter(mode => mode !== name) : [...hiddenModes, name])} />
          </View>)}
      </SettingsCard>
      <SettingsSection>Notifications</SettingsSection>
      <SettingsCard>
        <View style={[styles.row, styles.distributed]}>
          <View style={styles.flex}>
            <SettingDescription title="Completion alerts">Notify when a chat reply, generation, or Zot turn finishes in the background.</SettingDescription>
          </View>
          <SettingSwitch
            accessibilityLabel="Completion alerts"
            value={completionNotifications}
            onValueChange={(next) => onCompletionNotifications?.(next)}
          />
        </View>
      </SettingsCard>

      <SettingsSection>Knowledge bases</SettingsSection>
      <SettingsCard>
        <SettingDescription title="Wikipedia">Text-only archives for offline lookup in chat and the agent.</SettingDescription>
        <Action label="Manage archives" quiet onPress={onKnowledge} />
      </SettingsCard>

      <SettingsSection>Memory</SettingsSection>
      <SettingsCard>
        <SettingDescription title="What your host remembers">Facts saved from past conversations, used in chats with a paired host.</SettingDescription>
        <Action label="View memories" quiet onPress={onMemory} />
      </SettingsCard>

      <SettingsSection>Tool rounds</SettingsSection>
      <SettingsCard>
        <SettingDescription title="Round limit on this device">How many times a model on this phone may call tools in one reply. Empty for no limit. A host has its own setting.</SettingDescription>
        <TextInput accessibilityLabel="Tool round limit" style={styles.input} keyboardType="number-pad" maxLength={3}
          value={toolRounds ? String(toolRounds) : ''} placeholder="No limit"
          returnKeyType="done"
          onChangeText={(text) => { const rounds = Number.parseInt(text, 10); onToolRounds(rounds > 0 ? rounds : undefined); }} />
      </SettingsCard>

      <SettingsSection>Hosts</SettingsSection>
      <SettingsCard selected={saved.index.active === DEVICE_ID}>
        <SettingDescription title={<>This device{saved.index.active === DEVICE_ID ? '  ·  In use' : ''}</>}>Models run on this phone, with no host needed.</SettingDescription>
        <View style={styles.row}>
          {saved.index.active !== DEVICE_ID ? <Action label="Use this device" onPress={() => onSelect(DEVICE_ID)} /> : null}
          <Action label="Models" quiet onPress={onModels} />
        </View>
      </SettingsCard>
      {saved.index.hosts.map(({ id, user, renamed }) => {
        const credential = saved.credentials[id];
        if (!credential) return null;
        const active = saved.index.active === id;
        const label = hostLabel(saved.index, id, credential.origin);
        return <SettingsCard key={id} selected={active}>
          {renaming?.id === id ? <>
            <TextInput accessibilityLabel="Host name" autoFocus selectTextOnFocus style={styles.input} value={renaming.name}
              placeholder="Host name"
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
        </SettingsCard>;
      })}
      <Action label={saved.index.hosts.length ? 'Pair another host' : 'Pair a host'} quiet onPress={onAdd} />

      <SettingsSection>About</SettingsSection>
      <Action label="Open-source licences" quiet onPress={onLicenses} />
    </ScrollView>
  </KeyboardScreen>;
}
