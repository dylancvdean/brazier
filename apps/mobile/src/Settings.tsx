import { AudioLines, Bell, BookOpen, Brain, Ellipsis, Library, Monitor, Pencil, Plus, Scale, Smartphone, Trash2, Undo2, Users, Wrench } from 'lucide-react-native';
import { HostPreferences } from './HostPreferences.tsx';
import { VoiceSheet, type VoiceHost } from './Voice.tsx';
import type { daemonClient } from './api.ts';
import { SettingSwitch } from './SettingsUI.tsx';
import { useState } from 'react';
import { Alert, Pressable, ScrollView, Text, View } from 'react-native';
import { DEVICE_ID, identityName, type HostIndex, type Preferences } from './hosts.ts';
import type { SavedHosts } from './storage.ts';
import { accentChoices, useTheme, type ThemePreference } from './theme.ts';
import { Action, dragDismiss, ErrorText, Group, Header, IconButton, KeyboardScreen, Row, Segmented, Sheet, TextInput, useStyles } from './ui.tsx';

const themes = [['system', 'System'], ['light', 'Light'], ['dark', 'Dark']] as const satisfies readonly (readonly [ThemePreference, string])[];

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
  /** The host whose actions are open, and the name being typed for it. */
  const [managing, setManaging] = useState<string | null>(null);
  const [name, setName] = useState<string | null>(null);
  const [voiceSetup, setVoiceSetup] = useState(false);
  const { active, hosts } = saved.index;
  const onDevice = active === DEVICE_ID;
  const labelOf = (id: string) => hostLabel(saved.index, id, saved.credentials[id]?.origin ?? 'https://host');
  const managed = hosts.find(({ id }) => id === managing);
  const closeHost = () => { setManaging(null); setName(null); };
  const dictation = voiceHost?.features.audio_interfaces;

  return <KeyboardScreen onEdgeSwipe={onClose}>
    <Header title="Settings" onBack={onClose} />
    <ScrollView contentContainerStyle={[styles.panel, styles.settingsPanel]} keyboardShouldPersistTaps="handled" keyboardDismissMode={dragDismiss}>
      {error ? <ErrorText message={error} /> : null}

      <Group title="Run models on">
        <Row icon={Smartphone} title="This device" detail="No host needed" checked={onDevice} onPress={() => { if (!onDevice) onSelect(DEVICE_ID); }} />
        {hosts.filter(({ id }) => saved.credentials[id]).map(({ id, user }) => {
          const as = identityName(user);
          return <Row key={id} icon={Monitor} title={labelOf(id)} checked={active === id} onPress={() => { if (active !== id) onSelect(id); }}
            detail={[new URL(saved.credentials[id]!.origin).host, as ? `as ${as}${user?.role === 'admin' ? ', owner' : ''}` : ''].filter(Boolean).join('  ·  ')}
            trailing={<IconButton icon={Ellipsis} size={18} color={palette.muted} label={`Rename or remove ${labelOf(id)}`} onPress={() => setManaging(id)} />} />;
        })}
        <Row icon={Plus} title={hosts.length ? 'Pair another host' : 'Pair a host'} onPress={onAdd} />
      </Group>

      <Group title={onDevice || !active ? 'On this device' : `On ${labelOf(active)}`}>
        <Row icon={Library} title="Models" onPress={onDevice ? onModels : onHostModels} />
        <Row icon={Brain} title="Memory" detail="Facts a host remembers from past conversations" onPress={onMemory} />
        <Row icon={BookOpen} title="Knowledge" detail="Offline archives for chat and the agent" onPress={onKnowledge} />
        {voiceHost?.features.voice_enabled ? <Row icon={AudioLines} title="Voice" onPress={() => setVoiceSetup(true)} /> : null}
        {onUsers ? <Row icon={Users} title="Users" onPress={onUsers} /> : null}
      </Group>

      {client ? <HostPreferences client={client} onSaved={onDefaults} /> : voiceHost
        ? <Text style={[styles.listMeta, { paddingHorizontal: 4 }]}>Changing host defaults requires host management access.</Text> : null}

      <View style={styles.settingsGroup}>
        <Text accessibilityRole="header" style={styles.section}>Appearance</Text>
        <View style={[styles.card, styles.settingsCard]}>
          <Segmented label="Theme" options={themes} value={theme} onChange={onTheme} />
          <View accessibilityRole="radiogroup" accessibilityLabel="Accent color" style={[styles.distributed, { flexDirection: 'row' }]}>
            {accentChoices.map(choice => <Pressable key={choice.id} accessibilityRole="radio" accessibilityLabel={choice.name} hitSlop={3}
              accessibilityState={{ checked: (accent ?? 'ember') === choice.id }} onPress={() => onAccent(choice.id)}>
              <View style={[styles.accentRing, { borderColor: (accent ?? 'ember') === choice.id ? palette.text : 'transparent' }]}>
                <View style={[styles.accentSwatch, { backgroundColor: palette.dark ? choice.dark : choice.light }]} />
              </View>
            </Pressable>)}
          </View>
        </View>
      </View>

      {voiceHost ? <View style={styles.settingsGroup}>
        <Text accessibilityRole="header" style={styles.section}>Automatic chat titles</Text>
        <Segmented label="Automatic chat titles" value={titles ?? 'never'} onChange={onTitles}
          options={[['always', 'Always'], ['fast', 'Fast models'], ['never', 'Never']]} />
        <Text style={[styles.listMeta, { paddingHorizontal: 4 }]}>Asks the selected model for a title after the first reply. Fast models write
          at least 20 tokens a second. Incognito chats are excluded.</Text>
      </View> : null}
      {dictation?.batch_asr?.available && dictation.streaming_asr?.available ? <View style={styles.settingsGroup}>
        <Text accessibilityRole="header" style={styles.section}>Preferred dictation engine</Text>
        <Segmented label="Preferred dictation engine" value={voiceHost?.asr ?? 'batch'} onChange={onAsr} options={[['batch', 'Batch'], ['streaming', 'Streaming']]} />
      </View> : null}

      <Group title="Show in the menu" footer="Chat is always there.">
        {['Agent', 'Generate', ...(voiceHost ? ['Zots', 'Voice'] : [])].map(mode => <Row key={mode} title={mode}
          trailing={<SettingSwitch accessibilityLabel={'Show ' + mode} value={!hiddenModes.includes(mode)}
            onValueChange={on => onHiddenModes(on ? hiddenModes.filter(other => other !== mode) : [...hiddenModes, mode])} />} />)}
      </Group>

      <Group title="This phone">
        <Row icon={Bell} title="Completion alerts" detail="When a reply, agent task, generation or Zot turn finishes in the background"
          trailing={<SettingSwitch accessibilityLabel="Completion alerts" value={completionNotifications}
            onValueChange={(next) => onCompletionNotifications?.(next)} />} />
        <Row icon={Wrench} title="Tool rounds" detail="Limit per reply for models on this phone" trailing={<TextInput accessibilityLabel="Tool round limit"
          style={[styles.input, { minWidth: 88, minHeight: 38, paddingVertical: 6, textAlign: 'center' }]} keyboardType="number-pad" maxLength={3}
          value={toolRounds ? String(toolRounds) : ''} placeholder="No limit" returnKeyType="done"
          onChangeText={(text) => { const rounds = Number.parseInt(text, 10); onToolRounds(rounds > 0 ? rounds : undefined); }} />} />
        {onDevice ? null : <Row icon={Library} title="Models on this device" onPress={onModels} />}
        <Row icon={Scale} title="Open-source licences" onPress={onLicenses} />
      </Group>
    </ScrollView>

    <Sheet title={managed ? labelOf(managed.id) : ''} visible={!!managed} onClose={closeHost}>
      {managed ? <View style={styles.sheetBody}>
        <Text selectable style={styles.listMeta}>{saved.credentials[managed.id]?.origin}</Text>
        {name !== null ? <>
          <TextInput accessibilityLabel="Host name" autoFocus selectTextOnFocus style={styles.input} value={name} placeholder="Host name"
            returnKeyType="done" maxLength={60} onChangeText={setName}
            onSubmitEditing={() => { if (name.trim()) { onRename(managed.id, name); closeHost(); } }} />
          <Action label="Save" disabled={!name.trim()} onPress={() => { onRename(managed.id, name); closeHost(); }} />
        </> : <Group>
          <Row icon={Pencil} title="Rename" trailing={<View />} onPress={() => setName(labelOf(managed.id))} />
          {managed.renamed ? <Row icon={Undo2} title="Use the host’s own name" trailing={<View />} onPress={() => { onRename(managed.id, ''); closeHost(); }} /> : null}
          <Row icon={Trash2} title="Remove" danger onPress={() => Alert.alert(
            `Remove ${labelOf(managed.id)}?`, 'This device forgets the host. Revoke the device on the host to end its access.',
            [{ text: 'Cancel', style: 'cancel' }, { text: 'Remove', style: 'destructive', onPress: () => { closeHost(); onRemove(managed.id); } }],
          )} />
        </Group>}
      </View> : null}
    </Sheet>
    {voiceHost && voiceSetup ? <VoiceSheet host={voiceHost} mode="setup" close={() => setVoiceSetup(false)} insert={() => {}} /> : null}
  </KeyboardScreen>;
}
