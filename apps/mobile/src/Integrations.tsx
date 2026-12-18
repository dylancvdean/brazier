import { useState } from 'react';
import { Alert, Text, View } from 'react-native';
import type { daemonClient, Integration } from './api.ts';
import { Action, Busy, ErrorText, errorText, TextInput, useStyles } from './ui.tsx';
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
  return <>
    <Action quiet label={name} disabled={busy} onPress={() => {
      if (rows) { list(undefined); edit(undefined); report(''); } else void load();
    }} />
    {busy ? <Busy inline label="Contacting host…" /> : null}
    {error ? <ErrorText message={error} /> : null}
    {!rows ? null : !draft ? <>
      {rows.map(entry => <Action key={entry.id} disabled={busy} quiet label={(entry.name || entry.label || entry.id)
        + (entry.enabled ? '' : ' · Off')} onPress={() => begin(entry)} />)}
      <Action label={mcp ? 'Add MCP server' : 'Add provider'} disabled={busy} onPress={() => begin()} />
    </> : <>
      {field('id', 'Connection ID')}
      {mcp ? <>
        {field('name', 'Server name')}{field('command', 'Executable on the host')}{field('args', 'Arguments, one per line')}
      </> : <>
        {field('label', 'Name')}{field('base_url', 'Base URL')}
        {field('api_key', old?.has_api_key ? 'API key · saved' : 'API key')}
        {old?.has_api_key ? <Action quiet label={draft.api_key === '' ? 'Keep saved key' : 'Clear saved key on save'}
          onPress={() => edit({ ...draft, api_key: draft.api_key === '' ? undefined : '' })} /> : null}
        <View style={styles.row}><Text style={styles.body}>llama.cpp compatible</Text>
          <SettingSwitch accessibilityLabel="llama.cpp compatible" value={!!draft.llama_cpp_compatible}
            onValueChange={value => edit({ ...draft, llama_cpp_compatible: value })} /></View>
      </>}
      <View style={styles.row}><Text style={styles.body}>Enabled</Text>
        <SettingSwitch accessibilityLabel="Enabled" value={draft.enabled} onValueChange={enabled => edit({ ...draft, enabled })} /></View>
      <View style={styles.row}>
        <Action label="Save" disabled={busy} onPress={save} />
        <Action label="Cancel" quiet disabled={busy} onPress={() => edit(undefined)} />
        {old ? <Action danger label="Remove" disabled={busy} onPress={() => Alert.alert('Remove ' + old.id + ' from this host?',
          'This affects everyone using the host.', [{ text: 'Cancel', style: 'cancel' },
            { text: 'Remove', style: 'destructive', onPress: () => void load(() => client.changeIntegration(path, old)) }])} /> : null}
      </View>
    </>}
  </>;
}
