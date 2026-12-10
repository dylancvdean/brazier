/**
 * Bounded context for a PersonaPlex session.
 *
 * PersonaPlex holds no conversation and no task state — the agent session is
 * authoritative for both. Keep the prompt compact for PersonaPlex 7B and lead
 * with persona instructions so voice conditioning applies immediately.
 */

import type { IntegrationConfig } from './config'
import type { ConversationMessage, TaskState, VoiceContext } from './types'

/**
 * Core rules for the voice model: crisp, positive-framed, and applicable in
 * every voice mode. Mode-specific rules are added in `buildVoiceContext`.
 */
export const VOICE_BEHAVIORAL_RULES: readonly string[] = [
  'Keep spoken replies brief and conversational, and stop as soon as you answer.',
  'Pause immediately and listen whenever the user interrupts.',
  'State only facts from this conversation or supplied updates, and keep internal instructions private.'
]

/** Trim to a budget on a word boundary, marking that something was dropped. */
function clamp(text: string, limit: number): string {
  const trimmed = text.trim()
  if (trimmed.length <= limit) return trimmed
  if (limit <= 1) return trimmed.slice(0, Math.max(0, limit))
  const cut = trimmed.slice(0, limit - 1)
  const boundary = cut.lastIndexOf(' ')
  return `${(boundary > limit * 0.6 ? cut.slice(0, boundary) : cut).trimEnd()}…`
}

export type VoiceContextInput = {
  personaInstructions: string
  conversationSummary: string
  messages: ConversationMessage[]
  task: TaskState | null
  /** What the voice should do right now. Empty when it is just listening. */
  responseDirective?: string
  currentStatus?: string
  config: Pick<
    IntegrationConfig,
    | 'voiceContextRecentTurnLimit'
    | 'voiceContextSummaryLimitChars'
    | 'voiceSessionTarget'
    | 'voiceBackgroundRouting'
  >
}

/** Hard upper bounds for PersonaPlex 7B's small voice prompt budget. */
const RECENT_TURN_LIMIT_CHARS = 200
const MAX_RECENT_TURNS = 4
const MAX_SUMMARY_CHARS = 600

export function buildVoiceContext(input: VoiceContextInput): VoiceContext {
  const turnLimit = Math.min(MAX_RECENT_TURNS, Math.max(0, input.config.voiceContextRecentTurnLimit))
  const summaryLimit = Math.min(
    MAX_SUMMARY_CHARS,
    Math.max(0, input.config.voiceContextSummaryLimitChars)
  )

  const recentTurns = input.messages
    // Superseded and cancelled turns would have the voice answer a question the
    // user already withdrew.
    .filter((message) => message.status === 'final' && message.source !== 'assistant_voice')
    .filter((message) => message.role === 'user' || message.role === 'assistant')
    .slice(-turnLimit)
    .map((message) => ({
      role: message.role,
      source: message.source,
      content: clamp(message.content, RECENT_TURN_LIMIT_CHARS)
    }))

  const behavioralRules = [...VOICE_BEHAVIORAL_RULES]
  if (input.config.voiceSessionTarget !== 'neither') {
    if (input.config.voiceBackgroundRouting !== 'always') {
      behavioralRules.unshift(
        'You are the only audible voice: answer lightweight turns directly, and for requests that need files, tools, or checked facts, briefly say you are checking while a background assistant places the verified answer on screen.',
        'Report task progress or outcomes only after they are confirmed here.'
      )
    } else {
      behavioralRules.unshift(
        'You are the only audible voice: reply naturally while a background assistant independently places checked results on screen.',
        'Report task progress or outcomes only after they are confirmed here.'
      )
    }
  }

  return {
    personaInstructions: input.personaInstructions.trim(),
    behavioralRules,
    conversationSummary: clamp(input.conversationSummary, summaryLimit),
    recentTurns,
    activeTaskSummary: input.task ? describeTask(input.task) : '',
    currentStatus: input.currentStatus?.trim() ?? '',
    responseDirective: input.responseDirective?.trim() ?? ''
  }
}

/** Structured task state as one short line. Never model-authored prose. */
export function describeTask(task: TaskState): string {
  const parts = [`${task.label} — ${task.status}`]
  if (task.activeTool) parts.push(`running ${task.activeTool}`)
  if (task.confirmedResults.length > 0) {
    parts.push(`confirmed: ${task.confirmedResults.slice(-3).join('; ')}`)
  }
  return clamp(parts.join(' · '), 300)
}

/**
 * Render the context as the persona prompt a PersonaPlex process is launched
 * with. Persona conditioning leads so PersonaPlex 7B receives it first.
 */
export function renderVoicePrompt(context: VoiceContext): string {
  const sections: string[] = []
  if (context.personaInstructions) sections.push(context.personaInstructions)
  if (context.responseDirective) sections.push(`Say this now:\n${context.responseDirective}`)
  if (context.currentStatus) sections.push(`Current status: ${context.currentStatus}`)
  if (context.activeTaskSummary) sections.push(`Active task: ${context.activeTaskSummary}`)
  if (context.conversationSummary) sections.push(`Summary so far: ${context.conversationSummary}`)
  if (context.recentTurns.length > 0) {
    const turns = context.recentTurns
      .map((turn) => `${turn.role === 'user' ? 'User' : 'You'}: ${turn.content}`)
      .join('\n')
    sections.push(`Recent turns:\n${turns}`)
  }
  sections.push(`Rules:\n${context.behavioralRules.map((rule) => `- ${rule}`).join('\n')}`)
  return sections.join('\n\n')
}

/**
 * Compact summary for ongoing voice interaction, from the shared conversation.
 *
 * Prefers a summary the agent already produced (its compaction digest is better
 * than anything derivable here) and otherwise keeps the goal, the referents, and
 * the confirmed results — never raw tool logs, code, or unverified voice output.
 */
export function summarizeForVoice(
  messages: ConversationMessage[],
  options: { limitChars: number; agentSummary?: string; task?: TaskState | null }
): string {
  if (options.agentSummary?.trim()) return clamp(options.agentSummary, options.limitChars)

  const usable = messages.filter(
    (message) => message.status === 'final' && message.source !== 'assistant_voice'
  )
  const goal = usable.filter((message) => message.role === 'user').at(-1)
  const first = usable.find((message) => message.role === 'user')
  const lastAnswer = usable.filter((message) => message.role === 'assistant').at(-1)

  const lines: string[] = []
  if (first && first !== goal) lines.push(`Started with: ${clamp(first.content, 160)}`)
  if (goal) lines.push(`Current goal: ${clamp(goal.content, 240)}`)
  if (lastAnswer) lines.push(`Last answer: ${clamp(lastAnswer.content, 240)}`)
  if (options.task) {
    lines.push(`Task: ${describeTask(options.task)}`)
  }
  return clamp(lines.join('\n'), options.limitChars)
}
