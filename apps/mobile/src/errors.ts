/** What to show for a caught failure: plain words, never an object dump or an empty line. */
export function errorText(error: unknown): string {
  const message = (error instanceof Error ? error.message : typeof error === 'string' ? error : '').trim();
  if (!message) return 'Something went wrong. Try again.';
  if (/^(?:TypeError: )?(?:Network request failed|Failed to fetch|Load failed)$/i.test(message)) {
    return 'Could not reach the host. Check the network and try again.';
  }
  return sentence(message);
}

/** A host words its errors as lowercase fragments; show them as a sentence. */
function sentence(message: string): string {
  const first = message.split(/\s/, 1)[0];
  // A leading field or tool name (`sample_rate`, `web_search`) keeps its spelling.
  const start = /^[a-z][a-z’']*$/.test(first) ? message[0].toUpperCase() + message.slice(1) : message;
  return /[.!?…:)\]"”'’]$/.test(start) ? start : `${start}.`;
}

const RUN_STATUS: Record<string, string> = {
  idle: 'Not started', running: 'Running', completed: 'Completed', cancelled: 'Stopped', stopped: 'Stopped',
  failed: 'Failed', error: 'Failed', 'awaiting-approval': 'Needs approval', 'awaiting-input': 'Needs input',
};

/** The host's status word for an agent task's last run, as the user reads it. */
export function runStatusLabel(status: string | null | undefined): string {
  if (!status) return 'Not started';
  return RUN_STATUS[status] ?? status.charAt(0).toUpperCase() + status.slice(1).replace(/_/g, ' ');
}
