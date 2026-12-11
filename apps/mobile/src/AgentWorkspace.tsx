import { useEffect, useState } from 'react';
import { Pressable, ScrollView, Share, Text, TextInput, View } from 'react-native';
import { type AgentWorkspace } from './local/agent.ts';
import { SHELL_HELP, type workspace } from './local/shell.ts';
import { useTheme } from './theme.ts';
import { Action, Busy, ErrorText, errorText, Sheet, useStyles } from './ui.tsx';

export function AgentWorkspaceSheet({ api, id, close }: {
  api: AgentWorkspace; id: string; close: () => void;
}) {
  const styles = useStyles();
  const palette = useTheme();
  const [shell, setShell] = useState<ReturnType<typeof workspace> | null>(null);
  const [command, setCommand] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [text, setText] = useState('');
  const [selected, setSelected] = useState('');
  useEffect(() => {
    void api.read(id).then(setShell, (error) => setError(errorText(error)));
  }, [api, id]);
  async function run() {
    if (!command.trim() || busy) return;
    setBusy(true);
    setError('');
    try {
      const result = await api.execute(id, command);
      setShell(result.shell);
      setSelected('');
      setText('$ ' + command + '\n' + (result.output || 'Done.'));
      setCommand('');
    } catch (error) {
      setError(errorText(error));
    } finally {
      setBusy(false);
    }
  }
  return <Sheet visible title="Task workspace" onClose={close}>
    <ScrollView keyboardShouldPersistTaps="handled" contentContainerStyle={styles.panel}>
      <Text style={styles.listMeta}>Only this task can use these files. All branches share them. Deleting the task deletes its files.</Text>
      {error ? <ErrorText message={error} /> : null}
      {shell ? <>
        <Text style={styles.section}>Terminal · {shell.cwd()}</Text>
        <View style={styles.row}>
          <TextInput style={[styles.input, styles.flex, styles.mono]} accessibilityLabel="Shell command"
            placeholder="ls" placeholderTextColor={palette.muted} autoCorrect={false} autoCapitalize="none"
            editable={!busy} value={command} maxLength={8192} onChangeText={setCommand} onSubmitEditing={() => void run()} />
          <Action label="Run" disabled={busy || !command.trim()} onPress={() => void run()} />
        </View>
        <Text style={styles.listMeta}>{SHELL_HELP}</Text>
        <Text style={styles.section}>Files · {shell.files().length}</Text>
        {shell.files().map(({ path, data }) => <Pressable key={path} accessibilityRole="button"
          style={[styles.listItem, selected === path && styles.listItemOn]}
          onPress={() => { setText(data); setSelected(path); }}>
          <Text style={styles.listText}>{path}</Text>
          <Text style={styles.listMeta}>{data.length} chars</Text>
        </Pressable>)}
        {selected || text ? <View style={styles.card}>
          {selected ? <Text style={styles.label}>{selected}</Text> : null}
          <Text selectable style={styles.mono}>{text || '(empty)'}</Text>
          {text ? <Action label="Share text" quiet onPress={() => {
            void Share.share({ message: text }).catch((cause) => setError(errorText(cause)));
          }} /> : null}
        </View> : null}
      </> : !error ? <Busy label="Opening files…" /> : null}
    </ScrollView>
  </Sheet>;
}
