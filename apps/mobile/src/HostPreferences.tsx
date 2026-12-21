import { Integrations } from './Integrations.tsx';
import { useEffect, useState } from 'react';
import { Alert, ScrollView, Text, View } from 'react-native';
import type { daemonClient } from './api.ts';
import { groups, parseSetting, type HostSettings } from './hostFields.ts';
import { friendlyName } from './modelNames.ts';
import { modelKindFor } from './modelSettings.ts';
import { SettingSwitch } from './SettingsUI.tsx';
import { Action, Busy, ErrorText, Group, Row, Sheet, errorText, TextInput, useStyles } from './ui.tsx';

export function HostPreferences({ client, initial, onSaved, onClose }: {
  client: ReturnType<typeof daemonClient>; initial?: string; onSaved?: () => void; onClose?: () => void;
}) {
  const styles = useStyles();
  const [query, search] = useState('');
  const [title, select] = useState(initial);
  const [reload, refresh] = useState(0);
  const group = groups.find(g => g.title === title);
  const [values, setValues] = useState<HostSettings>();
  const [models, setModels] = useState<string[]>([]);
  const [edits, setEdits] = useState<Record<string, string | boolean>>({});
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const dirty = Object.keys(edits).length > 0;
  useEffect(() => {
    if (!group) return;
    let active = true;
    setValues(undefined);
    setError('');
    setEdits({});
    void client.runtimeSettings(group.path).then(data => {
      if (active) setValues(data);
    }, cause => { if (active) setError(errorText(cause)); });
    if (group.fields.some(([key]) => key.endsWith('_model'))) {
      void client.library().then(items => { if (active) setModels(items.map(item => item.id)); }, () => {});
    }
    return () => { active = false; };
  }, [client, group, reload]);

  function change(next?: string) {
    if (busy) return;
    const go = () => {
      if (!next && onClose) { onClose(); return; }
      setEdits({});
      setValues(undefined);
      select(next);
      refresh(n => n + 1);
    };
    if (!dirty) go();
    else Alert.alert('Discard unsaved changes?', title, [{ text: 'Keep editing', style: 'cancel' },
      { text: 'Discard', style: 'destructive', onPress: go }]);
  }
  async function save() {
    if (!group || !values) return;
    setBusy(true);
    setError('');
    try {
      const patch: HostSettings = {};
      for (const field of group.fields) {
        const key = field[0];
        if (key in edits) {
          const value = parseSetting(field, edits[key]);
          if (key !== 'brave_api_key' || value) patch[key] = value;
        }
      }
      await client.saveDefaults(values, patch, group.path);
      setEdits({});
      refresh(n => n + 1);
      onSaved?.();
      if (onClose) onClose();
      else select(undefined);
    } catch (cause) { setError(errorText(cause)); }
    finally { setBusy(false); }
  }

  return <>
    {!initial ? <View style={styles.settingsGroup}>
      <Text accessibilityRole="header" style={styles.section}>Host defaults</Text>
      <TextInput style={styles.input} placeholder="Search host settings" accessibilityLabel="Search host settings"
        value={query} onChangeText={search} clearButtonMode="while-editing" autoCorrect={false} />
      <Group footer="These apply to everyone who uses this host.">
        {groups.filter(g => [g.title, ...g.fields.map(f => f[1])].join(' ').toLowerCase().includes(query.trim().toLowerCase()))
          .map(g => <Row key={g.title} title={g.title} onPress={() => change(g.title)} />)}
        {['MCP servers', 'Remote models'].filter(name => name.toLowerCase().includes(query.trim().toLowerCase())).map(name =>
          <Integrations key={name} name={name} client={client} onSaved={onSaved} />)}
      </Group>
    </View> : null}
    {group ? <Sheet visible title={group.title} onClose={() => change()}>
      <ScrollView contentContainerStyle={styles.panel} keyboardShouldPersistTaps="handled">
        {group.hint ? <Text style={styles.listMeta}>{group.hint}</Text> : null}
        {!values && !error ? <Busy inline label="Loading settings…" /> : null}
        {values ? group.fields.map(([key, label, kind]) => {
          if (!(key in values) && key !== 'brave_api_key') return null;
          const value = edits[key] ?? (kind === 'secret' ? '' : values[key]);
          const set = (next: string | boolean) => setEdits(prev => ({ ...prev, [key]: next }));
          if (kind === 'flag') return <View key={key} style={styles.row}>
            <Text style={[styles.body, styles.flex]}>{label}</Text>
            <SettingSwitch accessibilityLabel={label} disabled={busy} value={value === true} onValueChange={set} />
          </View>;
          const choices = Array.isArray(kind) ? kind : key.endsWith('_model') ? ['', ...models.filter(id =>
            modelKindFor(id) === kind && (kind !== 'transcription' || id.startsWith(key === 'whisper_model' ? 'whisper:' : 'streaming-asr:')))] : null;
          return <View key={key} style={styles.field}>
            <Text style={styles.label}>{label}</Text>
            {choices ? <>
              {value != null && value !== '' && !choices.includes(value) ? <Text style={styles.listMeta}>{String(value)}</Text> : null}
              <ScrollView horizontal keyboardShouldPersistTaps="handled" contentContainerStyle={styles.row}>
                {choices.map(item => <Action small key={item} label={item ? (key.endsWith('_model') ? friendlyName(item) : item) : 'Automatic'}
                  quiet={item !== (value ?? '')} disabled={busy} onPress={() => set(item)} />)}
              </ScrollView>
            </> : <TextInput style={[styles.input, kind === 'prompt' && styles.invite]} accessibilityLabel={label} editable={!busy}
              autoCapitalize="none" autoCorrect={false} multiline={kind === 'prompt'} secureTextEntry={kind === 'secret'}
              placeholder={kind === 'secret' && (values[key] || (key === 'brave_api_key' && values.key_saved === true)) ? 'Saved · leave blank to keep' : 'Default'}
              value={String(value ?? '')} onChangeText={set} />}
          </View>;
        }) : null}
      </ScrollView>
      <View style={styles.settingsFooter}>
        {error ? <ErrorText message={error} /> : null}
        <View style={{ flexDirection: 'row', gap: 8 }}>
          <Action label="Reload" quiet disabled={busy} onPress={() => change(title)} />
          <View style={styles.flex}><Action label={busy ? 'Saving…' : 'Save to host'} disabled={!dirty || busy} onPress={() => void save()} /></View>
        </View>
      </View>
    </Sheet> : null}
  </>;
}
