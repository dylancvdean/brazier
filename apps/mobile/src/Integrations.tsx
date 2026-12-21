import { useState } from 'react';
import { Alert, ScrollView, Text, View } from 'react-native';
import type { daemonClient, Integration } from './api.ts';
import { Action, Busy, ErrorText, errorText, Group, Row, Sheet, TextInput, useStyles } from './ui.tsx';
import { SettingSwitch } from './SettingsUI.tsx';

export function Integrations({ name, client, onSaved }: {
  name: string; client: ReturnType<typeof daemonClient>; onSaved?: () => void;
}) {
  const mcp = name === 'MCP servers';
  const path = mcp ? '/api/v1/mcp/servers' : '/api/v1/remote/connections';
  const styles = useStyles();
  const [rows, list] = useState<Integration[]>();
  const [old, select] = useState<Integration>();
  const [draft, edit] = useState<Integration>();
  const [error, report] = useState('');
  const [busy, wait] = useState(false);
  const [open, setOpen] = useState(false);

  async function load(change?: () => Promise<void>) {
    wait(true);
    report('');
    try {
      if (change) {
        await change();
        edit(undefined);
        onSaved?.();
      }
      list(await client.integrations(path));
    } catch (cause) { report(errorText(cause)); }
    finally { wait(false); }
  }
  function begin(entry?: Integration) {
    select(entry);
    edit(entry ? { ...entry } : { id: '', enabled: false });
    report('');
  }
  function save() {
    if (!draft) return;
    if (mcp && (!draft.name?.trim() || !draft.command?.trim())) return report('Enter a server name and command.');
    if (!mcp && !/^https?:\/\//.test(draft.base_url ?? '')) return report('Enter an HTTP or HTTPS URL.');
    const next: Integration = mcp ? {
      id: draft.id, name: draft.name, command: draft.command, args: draft.args ?? [], enabled: draft.enabled,
    } : {
      id: draft.id, label: draft.label, base_url: draft.base_url, api_key: draft.api_key,
      llama_cpp_compatible: draft.llama_cpp_compatible, enabled: draft.enabled,
    };
    const commit = () => void load(() => client.changeIntegration(path, old, next));
    if (mcp && draft.enabled) Alert.alert('Run this command on the host?', [draft.command, ...draft.args ?? []].join(' '),
      [{ text: 'Cancel', style: 'cancel' }, { text: 'Save and start', onPress: commit }]);
    else commit();
  }
  function field(key: 'id' | 'name' | 'command' | 'args' | 'label' | 'base_url' | 'api_key', label: string) {
    if (!draft) return null;
    return <View style={styles.field}>
      <Text style={styles.label}>{label}</Text>
      <TextInput accessibilityLabel={label} style={styles.input} autoCorrect={false} autoCapitalize="none"
        editable={!busy && !(old && key === 'id')} multiline={key === 'args'} secureTextEntry={key === 'api_key'}
        value={key === 'args' ? draft.args?.join('\n') ?? '' : draft[key] ?? ''}
        onChangeText={text => edit({ ...draft, [key]: key === 'args' ? (text ? text.split('\n') : []) : text })} />
    </View>;
  }
  const close = () => { if (!busy) { setOpen(false); list(undefined); edit(undefined); report(''); } };
  return <>
    <Row title={name} onPress={() => { setOpen(true); void load(); }} />
    <Sheet title={draft ? (old ? old.name || old.label || old.id : mcp ? 'Add MCP server' : 'Add provider') : name} visible={open} onClose={close}>
      <ScrollView contentContainerStyle={styles.sheetBody} keyboardShouldPersistTaps="handled">
        {busy ? <Busy inline label="Contacting host…" /> : null}
        {error ? <ErrorText message={error} /> : null}
        {!rows ? null : !draft ? <>
          <Group>{rows.map(entry => <Row key={entry.id} disabled={busy} title={entry.name || entry.label || entry.id}
            value={entry.enabled ? 'On' : 'Off'} onPress={() => begin(entry)} />)}</Group>
          <Action quiet label={mcp ? 'Add MCP server' : 'Add provider'} disabled={busy} onPress={() => begin()} />
        </> : <>
          {field('id', 'Connection ID')}
          {mcp ? <>
            {field('name', 'Server name')}{field('command', 'Executable on the host')}{field('args', 'Arguments, one per line')}
          </> : <>
            {field('label', 'Name')}{field('base_url', 'Base URL')}
            {field('api_key', old?.has_api_key ? 'API key · saved' : 'API key')}
            {old?.has_api_key ? <Action small quiet label={draft.api_key === '' ? 'Keep saved key' : 'Clear saved key on save'}
              onPress={() => edit({ ...draft, api_key: draft.api_key === '' ? undefined : '' })} /> : null}
          </>}
          <Group>
            {mcp ? null : <Row title="llama.cpp compatible" trailing={<SettingSwitch accessibilityLabel="llama.cpp compatible" value={!!draft.llama_cpp_compatible}
              onValueChange={value => edit({ ...draft, llama_cpp_compatible: value })} />} />}
            <Row title="Enabled" trailing={<SettingSwitch accessibilityLabel="Enabled" value={draft.enabled} onValueChange={enabled => edit({ ...draft, enabled })} />} />
          </Group>
          <Action label="Save" disabled={busy} onPress={save} />
          <View style={{ flexDirection: 'row', gap: 8 }}>
            <View style={styles.flex}><Action label="Cancel" quiet disabled={busy} onPress={() => edit(undefined)} /></View>
            {old ? <Action danger label="Remove" disabled={busy} onPress={() => Alert.alert('Remove ' + old.id + ' from this host?',
              'This affects everyone using the host.', [{ text: 'Cancel', style: 'cancel' },
                { text: 'Remove', style: 'destructive', onPress: () => void load(() => client.changeIntegration(path, old)) }])} /> : null}
          </View>
        </>}
      </ScrollView>
    </Sheet>
  </>;
}
