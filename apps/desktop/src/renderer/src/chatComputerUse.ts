import { buildComputerUseTool, parseComputerCompletion } from '../../computer/adapters'
import type {
  ClientToolCall,
  ComputerAction,
  ComputerActionResult,
  ComputerSession,
  ComputerTarget,
  OpenAiFunctionTool
} from './api'
import type { Message } from './types'
import { localComputerRequest } from './daemonClient'

/**
 * Chat's `computer_use` tool. The model calls it like any other tool; the
 * action runs on the computer this app is on, whichever daemon serves the
 * model, and the person is asked before each one unless they turned that off.
 */
export const CHAT_COMPUTER_TOOL = 'computer_use'

const ENABLED_KEY = 'brazier.chatComputerUse.enabled'
const WITHOUT_ASKING_KEY = 'brazier.chatComputerUse.withoutAsking'
const TARGET_KEY = 'brazier.chatComputerUse.target'

export type ChatComputerSettings = {
  /** Offered to the model in chat. */
  enabled: boolean
  /** Run every action without asking. */
  withoutAsking: boolean
  target: ComputerTarget
}

function readFlag(key: string): boolean {
  try {
    return localStorage.getItem(key) === 'true'
  } catch {
    return false
  }
}

export function readChatComputerSettings(): ChatComputerSettings {
  let target: ComputerTarget = 'browser'
  try {
    if (localStorage.getItem(TARGET_KEY) === 'desktop') target = 'desktop'
  } catch {
    // Defaults apply.
  }
  return { enabled: readFlag(ENABLED_KEY), withoutAsking: readFlag(WITHOUT_ASKING_KEY), target }
}

export function writeChatComputerSettings(settings: ChatComputerSettings): void {
  try {
    localStorage.setItem(ENABLED_KEY, String(settings.enabled))
    localStorage.setItem(WITHOUT_ASKING_KEY, String(settings.withoutAsking))
    localStorage.setItem(TARGET_KEY, settings.target)
  } catch {
    // Best-effort persistence.
  }
}

/** Actions that only make sense inside Computer mode's own loop. */
const LOOP_ONLY_ACTIONS = ['pause_and_memorize_fact', 'ask_user_question', 'terminate']
const LOOP_ONLY_FIELDS = ['fact', 'question', 'response']

export function chatComputerTool(target: ComputerTarget): OpenAiFunctionTool {
  const tool = buildComputerUseTool(target, 'norm1000')
  const parameters = tool.function.parameters as {
    properties: Record<string, Record<string, unknown>>
  }
  const properties = Object.fromEntries(
    Object.entries(parameters.properties).filter(([name]) => !LOOP_ONLY_FIELDS.includes(name))
  )
  const actions = (properties.action.enum as string[]).filter(
    (action) => !LOOP_ONLY_ACTIONS.includes(action)
  )
  properties.action = { ...properties.action, enum: ['screenshot', ...actions] }
  const where =
    target === 'desktop' ? 'the screen of the user’s computer' : 'a browser on the user’s computer'
  return {
    type: 'function',
    function: {
      name: CHAT_COMPUTER_TOOL,
      description:
        `Look at and control ${where}, one action per call. ` +
        'Start with "screenshot" to see it. After every action you are shown a new screenshot. ' +
        'Coordinates are [x, y] from 0 to 1000, with [0, 0] the top-left corner. ' +
        'The user may decline an action; if they do, do not retry it.',
      parameters: { ...parameters, properties }
    }
  }
}

/** The action a call asks for, or why it cannot be read. */
export function chatComputerAction(call: ClientToolCall): ComputerAction {
  let args: Record<string, unknown>
  try {
    const parsed = JSON.parse(call.arguments || '{}') as unknown
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) throw new Error()
    args = parsed as Record<string, unknown>
  } catch {
    return { type: 'error', error: 'The arguments were not a JSON object.' }
  }
  if (args.action === 'screenshot') return { type: 'screenshot' }
  if (typeof args.action === 'string' && LOOP_ONLY_ACTIONS.includes(args.action)) {
    return { type: 'error', error: `"${args.action}" is not an action of this tool.` }
  }
  const [action] = parseComputerCompletion(
    { responseText: '', reasoningText: '', clientToolCalls: [call] },
    { dialect: 'openai-tools', coordinateSpace: 'norm1000' }
  ).actions
  return action ?? { type: 'error', error: 'No action was given.' }
}

function quoted(text: string, limit = 80): string {
  const flat = text.replace(/\s+/g, ' ').trim()
  return `“${flat.length > limit ? `${flat.slice(0, limit)}…` : flat}”`
}

function at(x: number, y: number): string {
  return `at ${Math.round(x / 10)}% across, ${Math.round(y / 10)}% down`
}

/** One line a person can read before allowing the action. */
export function describeChatComputerAction(action: ComputerAction): string {
  switch (action.type) {
    case 'screenshot':
      return 'Take a screenshot'
    case 'left_click':
      return `Click ${at(action.x, action.y)}`
    case 'right_click':
      return `Right-click ${at(action.x, action.y)}`
    case 'double_click':
      return `Double-click ${at(action.x, action.y)}`
    case 'triple_click':
      return `Triple-click ${at(action.x, action.y)}`
    case 'mouse_move':
      return `Move the pointer ${at(action.x, action.y)}`
    case 'left_click_drag':
      return `Drag from ${at(action.start_x, action.start_y).slice(3)} to ${at(action.end_x, action.end_y).slice(3)}`
    case 'type':
      return `Type ${quoted(action.text)}`
    case 'keypress':
      return `Press ${action.keys.join(' + ')}`
    case 'scroll':
      return `Scroll ${action.delta_y < 0 ? 'up' : action.delta_y > 0 ? 'down' : 'sideways'} ${at(action.x, action.y)}`
    case 'wait':
      return 'Wait'
    case 'visit_url':
      return `Open ${quoted(action.url, 120)}`
    case 'web_search':
      return `Search the web for ${quoted(action.query)}`
    default:
      return 'Run a computer action'
  }
}

export type ChatComputerDecision = 'deny' | 'once' | 'session'

export type ChatComputerOutcome = {
  output: string
  is_error: boolean
  screenshot?: { base64: string; mimeType: string }
}

type RunOptions = {
  /** What "this session" is: approvals and the browser or desktop session are kept per chat. */
  conversationId: string
  call: ClientToolCall
  settings: ChatComputerSettings
  modelId: string
  signal: AbortSignal
  ask: (request: { summary: string; target: ComputerTarget }) => Promise<ChatComputerDecision>
}

const sessions = new Map<string, ComputerSession>()
const allowedForSession = new Set<string>()
/** "Allow for this session" covers the chat and the target the prompt named, not the other target. */
function grantKey(conversationId: string, target: ComputerTarget): string {
  return `${target}:${conversationId}`
}
let desktopActiveFor: string | null = null

function post<T>(path: string, body: unknown): Promise<T> {
  return localComputerRequest<T>(path, { method: 'POST', body: JSON.stringify(body) })
}

async function sessionFor(options: RunOptions): Promise<ComputerSession> {
  const key = options.conversationId
  const existing = sessions.get(key)
  if (existing && existing.target === options.settings.target) return existing
  // Asking happens here in the app, before the action is sent, so the daemon
  // session itself does not ask again.
  const created = await post<ComputerSession>('/api/v1/computer/sessions', {
    title: 'Chat',
    target: options.settings.target,
    model_id: options.modelId,
    permission_mode: 'allow-all',
    confirm_elevated_permissions: true
  })
  sessions.set(key, created)
  return created
}

/** Close what a deleted chat was using: its browser, and its "this session" approvals. */
export function forgetChatComputer(conversationId: string): void {
  for (const target of ['browser', 'desktop'] as const) {
    allowedForSession.delete(grantKey(conversationId, target))
  }
  const session = sessions.get(conversationId)
  if (!session) return
  sessions.delete(conversationId)
  void localComputerRequest(`/api/v1/computer/sessions/${encodeURIComponent(session.id)}`, {
    method: 'DELETE'
  }).catch(() => undefined)
}

async function holdDesktop(session: ComputerSession): Promise<void> {
  if (session.target !== 'desktop' || desktopActiveFor === session.id) return
  await window.brazier.computer.setActive(true)
  try {
    await post(`/api/v1/computer/sessions/${encodeURIComponent(session.id)}/safety-authority`, {
      active: true
    })
  } catch (cause) {
    await window.brazier.computer.setActive(false)
    throw cause
  }
  desktopActiveFor = session.id
}

/** Give the desktop back when the reply that was using it ends or is stopped. */
export async function releaseChatComputer(): Promise<void> {
  const id = desktopActiveFor
  if (!id) return
  desktopActiveFor = null
  await post(`/api/v1/computer/sessions/${encodeURIComponent(id)}/safety-authority`, {
    active: false
  }).catch(() => undefined)
  await window.brazier.computer.setActive(false).catch(() => undefined)
}

/** Whether a chat reply currently holds the desktop, so Escape should stop it. */
export function chatComputerHoldsDesktop(): boolean {
  return desktopActiveFor !== null
}

function failure(message: string): ChatComputerOutcome {
  return { output: `Error: ${message}`, is_error: true }
}

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

export async function runChatComputerCall(options: RunOptions): Promise<ChatComputerOutcome> {
  const action = chatComputerAction(options.call)
  if (action.type === 'error') return failure(action.error)

  const grant = grantKey(options.conversationId, options.settings.target)
  if (!options.settings.withoutAsking && !allowedForSession.has(grant)) {
    const decision = await options.ask({
      summary: describeChatComputerAction(action),
      target: options.settings.target
    })
    if (decision === 'deny') {
      return failure('the user declined this action. Do not retry it; ask what they would like instead.')
    }
    if (decision === 'session') allowedForSession.add(grant)
  }
  if (options.signal.aborted) throw new DOMException('Stopped.', 'AbortError')

  let result: ComputerActionResult
  try {
    const stopIfAborted = (): void => {
      if (options.signal.aborted) throw new DOMException('Stopped.', 'AbortError')
    }
    let session = await sessionFor(options)
    try {
      stopIfAborted()
      await holdDesktop(session)
      stopIfAborted()
      result = await post('/api/v1/computer/exec', { session_id: session.id, action })
    } catch (cause) {
      // The daemon restarted or the session was removed: start a fresh one once.
      if (!/not found|no such|unknown session/i.test(errorText(cause))) throw cause
      sessions.delete(options.conversationId)
      if (desktopActiveFor === session.id) desktopActiveFor = null
      session = await sessionFor(options)
      stopIfAborted()
      await holdDesktop(session)
      stopIfAborted()
      result = await post('/api/v1/computer/exec', { session_id: session.id, action })
    }
    if (!result.screenshot_base64 && (result.status === 'ok' || result.status === 'finished')) {
      const shot = await post<ComputerActionResult>(
        `/api/v1/computer/sessions/${encodeURIComponent(session.id)}/screenshot`,
        {}
      ).catch(() => null)
      if (shot?.screenshot_base64) {
        result = { ...result, screenshot_base64: shot.screenshot_base64, mime_type: shot.mime_type }
      }
    }
  } catch (cause) {
    if ((cause as Error).name === 'AbortError') throw cause
    return failure(errorText(cause))
  }
  if (options.signal.aborted) throw new DOMException('Stopped.', 'AbortError')

  if (result.status !== 'ok' && result.status !== 'finished') {
    return failure(result.message || `the action was ${result.status}.`)
  }
  const page = [result.title, result.url].filter(Boolean).join(' · ')
  const screenshot = result.screenshot_base64
    ? { base64: result.screenshot_base64, mimeType: result.mime_type || 'image/png' }
    : undefined
  return {
    output:
      `${action.type === 'screenshot' ? 'Screenshot taken.' : 'Done.'}` +
      (page ? ` Now showing: ${page}.` : '') +
      (screenshot ? ' The screenshot follows.' : ' No screenshot could be taken.'),
    is_error: false,
    screenshot
  }
}

/** The user-role message that hands the model a screenshot opens with this; see `isHostMediaContext`. */
export const CHAT_COMPUTER_SCREENSHOT_NOTE =
  '[Automatic note from Brazier, not written by the user] Screenshot after the computer action.'

/** How many of the latest screenshots a request carries; older ones cost context for little. */
const SCREENSHOTS_KEPT = 3

function isScreenshotMessage(message: Message): boolean {
  if (message.role !== 'user' || typeof message.content === 'string') return false
  const first = message.content[0]
  return first?.type === 'text' && first.text === CHAT_COMPUTER_SCREENSHOT_NOTE
}

/** The messages to send, with all but the latest screenshots replaced by a line of text. */
export function dropOldComputerScreenshots(messages: Message[]): Message[] {
  let kept = 0
  const result = [...messages]
  for (let index = result.length - 1; index >= 0; index -= 1) {
    if (!isScreenshotMessage(result[index])) continue
    kept += 1
    if (kept > SCREENSHOTS_KEPT) {
      result[index] = {
        ...result[index],
        content: `${CHAT_COMPUTER_SCREENSHOT_NOTE} (An older screenshot, no longer shown.)`
      }
    }
  }
  return result
}
