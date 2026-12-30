import { Pencil, Trash2 } from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { Alert, ScrollView, Text, View } from 'react-native';
import type { AgentApi, WorktreeCleanup } from './agent/rest.ts';
import { runIsActive, type AgentSessionSummary } from './agent/state.ts';
import { DaemonError } from './api.ts';
import { Action, Busy, ErrorText, errorText, Group, Row, Sheet, TextInput, useStyles } from './ui.tsx';

type Props = {
  api: AgentApi; task: AgentSessionSummary; hostName: string; running: boolean; supportsWorktrees: boolean;
  onClose: () => void; onDeleted: () => void; onRenamed: (name: string) => void; onUnauthorized: (error: unknown) => void;
};

/** Keep host failures visible in the drawer. Destructive actions always need a second tap. */
export function TaskMenu({ api, task, hostName, running, supportsWorktrees, onClose, onDeleted, onRenamed, onUnauthorized }: Props) {
  const styles = useStyles();
  const [title, setTitle] = useState(task.title);
  const [renaming, setRenaming] = useState(false);
  const [review, setReview] = useState<WorktreeCleanup | null>(null);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const pending = useRef(false);
  const reader = useRef<AbortController | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    reader.current = controller;
    return () => controller.abort();
  }, []);
  const locked = running || runIsActive(task.last_run_status);

  async function perform(label: string, work: () => Promise<void>) {
    if (pending.current || reader.current?.signal.aborted) return;
    pending.current = true;
    setError('');
    setBusy(label);
    try {
      await work();
    } catch (cause) {
      if (reader.current?.signal.aborted) return;
      if (cause instanceof DaemonError && (cause.status === 401 || cause.status === 403)) onUnauthorized(cause);
      setReview(null);
      setError(errorText(cause));
    } finally {
      pending.current = false;
      setBusy('');
    }
  }

  function rename() {
    const name = title.trim();
    if (!name) return;
    if (name === task.title) { onClose(); return; }
    void perform('Saving…', async () => {
      const updated = await api.patchSession(task.id, { title: name });
      if (updated.id !== task.id || !updated.title) throw new Error('Reopen the task to check its title.');
      onRenamed(updated.title);
    });
  }

  function confirm(tree: WorktreeCleanup | null) {
    if (locked || reader.current?.signal.aborted) return;
    const discard = !!tree?.has_discardable_changes;
    Alert.alert(discard ? 'Discard changes and delete task?' : 'Delete this task?',
      '“' + task.title + '” and its history will be removed from ' + hostName + '. ' +
      (discard ? 'Unapplied edits in the worktree will be lost. ' : '') + 'This cannot be undone.', [
        { text: 'Cancel', style: 'cancel' },
        { text: discard ? 'Discard and delete' : 'Delete', style: 'destructive', onPress: () =>
          void perform('Deleting…', async () => {
            await api.deleteSession(task.id, tree, discard);
            onDeleted();
          }) },
      ], { cancelable: true });
  }

  function inspect() {
    if (locked) return;
    if (!supportsWorktrees && !task.runtime_metadata?.worktree) { confirm(null); return; }
    void perform('Checking task…', async () => {
      const tree = await api.reviewCleanup(task, reader.current?.signal);
      if (reader.current?.signal.aborted) return;
      if (tree) setReview(tree);
      else confirm(null);
    });
  }

  return <Sheet title={renaming ? 'Rename task' : review ? 'Review before deleting' : task.title} visible
    onClose={() => { if (!pending.current || busy === 'Checking task…') onClose(); }}>
    <ScrollView contentContainerStyle={styles.sheetBody} keyboardShouldPersistTaps="handled">
      {error ? <ErrorText message={error} /> : null}
      {busy ? <Busy inline label={busy} /> : null}
      {renaming ? <>
        <TextInput accessibilityLabel="Title" style={styles.input} value={title} onChangeText={setTitle}
          autoFocus selectTextOnFocus maxLength={120} returnKeyType="done" editable={!busy} onSubmitEditing={rename} />
        <Action label="Save" disabled={!!busy || !title.trim()} onPress={rename} />
      </> : review ? <>
        <Text style={styles.body}>Deleting this task removes its history on {hostName}.
          {review.exists ? ' The isolated checkout will be removed. Commits stay on ' + review.branch + '.' : ' The isolated checkout is already gone.'}</Text>
        <Text selectable style={styles.listMeta}>{review.path}</Text>
        {review.has_discardable_changes ? <>
          <Text style={styles.body}>Unapplied edits, including staged versions, will be lost. To keep them, cancel and review the worktree in the task.</Text>
          {review.uncommitted_paths?.length ? <Text selectable style={styles.listMeta}>
            {review.uncommitted_paths.join('\n')}{(review.uncommitted_count ?? 0) > review.uncommitted_paths.length
              ? '\nand ' + (review.uncommitted_count! - review.uncommitted_paths.length) + ' more' : ''}
          </Text> : null}
        </> : null}
        <Action danger label={review.has_discardable_changes ? 'Discard changes and delete' : 'Delete task'}
          disabled={!!busy || locked} onPress={() => confirm(review)} />
        <Action quiet label="Cancel" disabled={!!busy} onPress={onClose} />
      </> : <Group footer={locked ? 'Stop the running task before deleting it.' : undefined}>
        <Row icon={Pencil} title="Rename" disabled={!!busy} trailing={<View />} onPress={() => { setError(''); setRenaming(true); }} />
        <Row icon={Trash2} title="Delete" danger disabled={!!busy || locked} onPress={inspect} />
      </Group>}
    </ScrollView>
  </Sheet>;
}
