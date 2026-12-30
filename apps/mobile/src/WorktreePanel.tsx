import { RotateCw } from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { Alert, FlatList, Text, View } from 'react-native';
import { DaemonError } from './api.ts';
import type { AgentApi, WorktreeReview } from './agent/rest.ts';
import type { AgentSessionSummary } from './agent/state.ts';
import { Action, Busy, ErrorText, errorText, Group, IconButton, Row, useStyles } from './ui.tsx';

type Props = {
  api: AgentApi; hostName: string; task: AgentSessionSummary; visible: boolean;
  canReview: boolean; locked: boolean; unfinished: boolean; busy: string;
  apply: (revision: WorktreeReview['revision']) => Promise<void>;
  onUnauthorized: (error: unknown) => void;
};

/** Review file names on the owning host. A confirmation applies only the revision shown here. */
export function WorktreePanel({ api, task, hostName, visible, canReview, locked, unfinished, busy, apply, onUnauthorized }: Props) {
  const styles = useStyles();
  const worktree = task.runtime_metadata?.worktree;
  const [result, setResult] = useState<Awaited<ReturnType<AgentApi['reviewWorktree']>> | null>(null);
  const [failure, setFailure] = useState('');
  const [refresh, setRefresh] = useState(0);
  const report = useRef(onUnauthorized);
  report.current = onUnauthorized;
  useEffect(() => {
    setResult(null);
    setFailure('');
    if (!visible || !canReview) return;
    const reader = new AbortController();
    void api.reviewWorktree(task, reader.signal).then(snapshot => {
      if (!reader.signal.aborted) setResult(snapshot);
    }, cause => {
      if (reader.signal.aborted) return;
      if (cause instanceof DaemonError && cause.status === 401) report.current(cause);
      setFailure(errorText(cause));
    });
    return () => reader.abort();
  }, [api, task, visible, canReview, refresh]);

  const changes = result?.review.changed_paths ?? [];
  const count = changes.length + (changes.length === 1 ? ' file' : ' files');
  const blocked = !result ? '' : result.running ? 'Wait for the task to finish before applying changes.'
    : !changes.length ? 'No changes to apply.'
    : unfinished ? 'Finish or end the interrupted task before applying changes.'
    : !result.review.source_clean ? 'The source checkout has local changes. Commit or stash them on the host, then refresh.' : '';
  const confirm = () => {
    if (!result || locked || blocked) return;
    const { revision } = result.review;
    Alert.alert('Apply ' + count + '?',
      'Copy changes from ' + revision.worktree.branch + ' into ' + revision.worktree.source_path + ' on ' + hostName +
        '. Changes stay unstaged. The task keeps its separate checkout.', [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Apply changes', onPress: () => void apply(revision).catch(cause => {
          // The source or task may have changed. Invalidate the old review
          // and wait for an explicit refresh before offering Apply again.
          setResult(null);
          if (cause instanceof DaemonError && cause.status === 401) report.current(cause);
          setFailure(errorText(cause));
        }) },
      ]);
  };
  return <FlatList contentContainerStyle={styles.sheetBody} data={changes} keyExtractor={(path, i) => i + path}
    ListHeaderComponent={<View style={{ gap: 12 }}>
      <Text style={styles.listMeta}>This task works in a separate checkout on {hostName}.</Text>
      <Group>
        {worktree?.branch ? <Row title="Branch" detail={worktree.branch} /> : null}
        <Row title="Working folder" detail={task.workspace_path ?? ''} />
        {worktree?.source_path ? <Row title="Source folder" detail={worktree.source_path} /> : null}
      </Group>
      {canReview ? <>
        <View style={styles.inline}>
          <Text accessibilityRole="header" style={[styles.section, styles.flex]}>
            {changes.length ? 'Changes · ' + count : 'Changes'}
          </Text>
          <IconButton icon={RotateCw} label="Refresh changes" disabled={locked || (!result && !failure)}
            onPress={() => setRefresh(n => n + 1)} />
        </View>
        {busy || (!result && !failure) ? <Busy inline label={busy || 'Checking files…'} /> : null}
        {failure ? <ErrorText message={failure} /> : null}
        {blocked ? <Text style={styles.listMeta}>{blocked}</Text> : null}
      </> : <Text style={styles.listMeta}>Review and apply changes on the desktop or update Brazier on this host.</Text>}
    </View>}
    renderItem={({ item }) => <Text selectable style={styles.mono}>{item}</Text>}
    ListFooterComponent={changes.length && !blocked ?
      <Action label="Apply to source checkout" disabled={locked} onPress={confirm} /> : null} />;
}
