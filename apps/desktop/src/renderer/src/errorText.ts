const IPC_PREFIX = /^Error invoking remote method '[^']*': (?:[A-Za-z]*Error: )?/
const NETWORK_FAILURE =
  /^(?:TypeError: )?(?:Failed to fetch|Load failed|fetch failed|network error|NetworkError when attempting to fetch resource\.?)$/i
const ABORTED = /^(?:signal is aborted without reason|The user aborted a request\.|The operation was aborted\.?)$/i
const HTTP_STATUS = /^Request failed with status (\d{3})\.$/

export const UNREACHABLE_TEXT =
  'Could not reach Brazier on the selected connection. Check that it is running and that the network is up, then try again.'

function statusText(status: number): string {
  if (status === 401) return 'This connection is no longer authorized. Pair again or replace its key in Manage → Connections.'
  if (status === 403) return 'This connection does not have permission for that action.'
  if (status === 404) return 'The connected Brazier does not support this action. Update it and try again.'
  if (status === 429) return 'Too many requests. Wait a moment and try again.'
  if (status >= 500) return `Brazier ran into a problem handling that request (HTTP ${status}). Try again.`
  return `The request was refused (HTTP ${status}).`
}

/** What to show the user for a caught failure: plain words, never a stack trace or an object dump. */
export function errorText(cause: unknown): string {
  const raw = cause instanceof Error ? cause.message : typeof cause === 'string' ? cause : ''
  const message = raw.replace(IPC_PREFIX, '').trim()
  if (!message) return 'Something went wrong. Try again.'
  if (NETWORK_FAILURE.test(message)) return UNREACHABLE_TEXT
  if (ABORTED.test(message)) return 'The request was cancelled.'
  const status = HTTP_STATUS.exec(message)
  if (status) return statusText(Number(status[1]))
  return sentence(message)
}

/** The daemon words its errors as lowercase fragments; show them as a sentence. */
function sentence(message: string): string {
  const first = message.split(/\s/, 1)[0]
  // A leading field or tool name (`sample_rate`, `web_search`) keeps its spelling.
  const start = /^[a-z][a-z’']*$/.test(first) ? message[0].toUpperCase() + message.slice(1) : message
  return /[.!?…:)\]"”'’]$/.test(start) ? start : `${start}.`
}

const RUN_STATUS: Record<string, string> = {
  idle: 'Not started',
  running: 'Running',
  completed: 'Completed',
  cancelled: 'Stopped',
  stopped: 'Stopped',
  failed: 'Failed',
  error: 'Failed'
}

/** The host's status word for an agent task's last run, as the user reads it. */
export function runStatusLabel(status: string | null | undefined): string {
  if (!status) return 'Not started'
  return RUN_STATUS[status] ?? status.charAt(0).toUpperCase() + status.slice(1).replace(/_/g, ' ')
}
