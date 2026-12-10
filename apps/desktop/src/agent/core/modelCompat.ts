/**
 * Compatibility handling for local models with inconsistent tool calling.
 *
 * Small local models emit tool arguments as JSON in a string, wrap them in an
 * extra object, invent parameter names, or fence them in Markdown. Repairing
 * that here keeps the tool schemas honest — the daemon still validates and
 * still refuses anything it does not understand.
 */

import type { AgentModelCapabilities, AgentToolDefinition } from './types'

/** Model families that follow tool schemas reliably enough for parallel calls. */
const STRONG_TOOL_FAMILIES = [
  'gpt-oss',
  'qwen3',
  'qwen2.5-coder',
  'qwen2.5',
  'qwq',
  'devstral',
  'glm-4',
  'kimi',
  'deepseek-v3',
  'deepseek-r1',
  'mistral-large',
  'mistral-small',
  'ministral',
  'codestral',
  'gemma-3',
  'gemma-4',
  'gemma4',
  'bonsai',
  'llama-3.1',
  'llama-3.3',
  'llama-4',
  'minimax',
  'nemotron',
  'phi-4',
  'smollm3',
  'claude-',
  'gpt-4',
  'gpt-5',
  'o1',
  'o3',
  'o4',
  'gemini-',
  'grok-'
]

/** Families that stream reasoning as a separate channel or thinking block. */
const REASONING_FAMILIES = [
  'gpt-oss',
  'deepseek-r1',
  'qwen3',
  'qwq',
  'magistral',
  'glm-4',
  'kimi',
  'gemma-3',
  'gemma-4',
  'gemma4',
  'bonsai',
  'llama-3.1',
  'llama-3.3',
  'llama-4',
  'qwen2.5',
  'mistral-small',
  'ministral',
  'minimax',
  'nemotron',
  'phi-4',
  'smollm3',
  'claude-',
  'gpt-4',
  'gpt-5',
  'o1',
  'o3',
  'o4',
  'gemini-',
  'grok-'
]

/** Small parameter variants (<= 7B, plus Gemma E2B/E4B) stay single-tool per turn. */
const SMALL_PARAM_VARIANT_RE =
  /(?:^|[-_:./])(0\.\d+|[1-6](?:\.\d+)?|7(?:\.0)?|e[24])b(?:$|[-_:./])/i

/**
 * Conservative capability guess from a Brazier model id. Wrong guesses cost a
 * repair pass or an extra turn, never correctness: the daemon validates every
 * call regardless.
 */
export function inferModelCapabilities(modelId: string): AgentModelCapabilities {
  const id = modelId.toLowerCase()
  const isSmall = SMALL_PARAM_VARIANT_RE.test(id)
  const strong = STRONG_TOOL_FAMILIES.some((family) => id.includes(family))
  const canParallel = strong && !isSmall
  const reasoning = REASONING_FAMILIES.some((family) => id.includes(family))
  const harmony = id.includes('gpt-oss') || id.includes('gpt_oss') || id.includes('gptoss')
  return {
    nativeToolCalling: true,
    parallelToolCalling: canParallel,
    supportsReasoningStream: reasoning,
    harmony,
    reliableJson: strong,
    // One call per turn keeps a weak or small model's mistakes cheap to recover from.
    maxToolsPerTurn: canParallel ? undefined : 1
  }
}

/**
 * Tool names a model may reach for, mapped to Brazier's canonical tools: the
 * names Brazier used before its pi-shaped core (still present in restored
 * transcripts), and common training-set names.
 *
 * `shell_run` and `fs_search` are left out on purpose. Their arguments do not
 * carry over (`cwd` has no place in `bash`, and a literal `query` is not a
 * regex `pattern`), so a repeated call is reported as an unknown tool and the
 * model makes it again in the current shape.
 */
const TOOL_NAME_ALIASES: Record<string, string> = {
  fs_read: 'read',
  fs_write: 'write',
  fs_patch: 'edit',
  fs_find: 'find',
  fs_list: 'ls',
  fs_edit: 'edit',
  edit_file: 'edit',
  str_replace_editor: 'edit',
  replace_in_file: 'edit',
  read_file: 'read',
  view_file: 'read',
  write_file: 'write',
  create_file: 'write',
  list_dir: 'ls',
  sh: 'bash',
  run_command: 'bash',
  execute_command: 'bash',
  ripgrep: 'grep',
  search_files: 'grep',
  find_files: 'find',
  glob: 'find'
}

/**
 * Resolve a raw model-emitted tool name (including `functions.*` Harmony prefix
 * and common training-set tool aliases) onto an enabled canonical tool.
 *
 * Never rewrites a name that is already directly enabled, and never maps onto a
 * canonical tool that is disabled in this session.
 */
export function resolveToolNameAlias(rawName: string, enabledTools: readonly string[]): string {
  const trimmed = rawName.trim()
  if (!trimmed) return trimmed
  if (enabledTools.includes(trimmed)) return trimmed

  const withoutNamespace = trimmed.startsWith('functions.')
    ? trimmed.slice('functions.'.length)
    : trimmed
  if (withoutNamespace !== trimmed && enabledTools.includes(withoutNamespace)) {
    return withoutNamespace
  }

  const canonical = TOOL_NAME_ALIASES[withoutNamespace.toLowerCase()]
  if (canonical && enabledTools.includes(canonical)) {
    return canonical
  }

  return trimmed
}

/** Parameter names models commonly reach for instead of the real one. */
const ARGUMENT_ALIASES: Record<string, string[]> = {
  path: ['file_path', 'filepath', 'filename', 'file', 'dir', 'directory', 'target', 'file_name'],
  content: ['contents', 'text', 'body', 'data', 'new_content', 'file_content'],
  command: ['cmd', 'shell', 'script', 'command_line', 'bash'],
  query: ['pattern', 'search', 'term', 'needle', 'text_to_find'],
  pattern: ['query', 'regex', 'search', 'glob_pattern'],
  offset: ['start_line', 'line', 'start'],
  limit: ['line_count', 'max_results', 'max_lines'],
  ignoreCase: ['ignore_case', 'case_insensitive'],
  old_string: ['old', 'old_text', 'search_string', 'find'],
  new_string: ['new', 'new_text', 'replace_string', 'replacement'],
  from: ['source', 'src', 'old_path'],
  to: ['destination', 'dest', 'new_path'],
  process_id: ['pid', 'id', 'processId'],
  recursive: ['force'],
  reason: ['why', 'justification', 'explanation']
}

/** Wrapper keys models add around the real argument object. */
const WRAPPER_KEYS = ['input', 'arguments', 'args', 'parameters', 'params', 'tool_input', 'kwargs']

/** Strip Markdown fences a model wrapped around JSON. */
function stripFences(text: string): string {
  const trimmed = text.trim()
  if (!trimmed.startsWith('```')) return trimmed
  return trimmed
    .replace(/^```[a-zA-Z]*\s*/, '')
    .replace(/```$/, '')
    .trim()
}

/** Parse a JSON object out of text, tolerating fences and trailing prose. */
export function parseLooseJson(text: string): unknown {
  const cleaned = stripFences(text)
  try {
    return JSON.parse(cleaned)
  } catch {
    // Fall back to the outermost {...} span, which survives trailing commentary.
    const start = cleaned.indexOf('{')
    const end = cleaned.lastIndexOf('}')
    if (start >= 0 && end > start) {
      try {
        return JSON.parse(cleaned.slice(start, end + 1))
      } catch {
        return undefined
      }
    }
    return undefined
  }
}

type PropertySchema = {
  type?: string | string[]
  enum?: unknown[]
}

type SchemaShape = {
  properties: Record<string, PropertySchema>
  required: string[]
  additionalProperties: boolean
}

function schemaShape(schema: Record<string, unknown>): SchemaShape {
  const properties = (schema.properties as SchemaShape['properties'] | undefined) ?? {}
  const required = Array.isArray(schema.required) ? (schema.required as string[]) : []
  return {
    properties,
    required,
    additionalProperties: schema.additionalProperties !== false
  }
}

function primaryType(declared?: PropertySchema): string | undefined {
  if (!declared?.type) return undefined
  if (typeof declared.type === 'string') return declared.type
  return declared.type.find((entry) => entry !== 'null') ?? declared.type[0]
}

/**
 * Coerce one value toward its declared type. Providers hand back strings for
 * numbers and booleans often enough that this is worth doing before validation.
 */
function coerceValue(value: unknown, declared?: PropertySchema): unknown {
  if (declared?.enum && typeof value === 'string') {
    const match = declared.enum.find(
      (candidate) =>
        typeof candidate === 'string' && candidate.toLowerCase() === value.trim().toLowerCase()
    )
    if (match !== undefined) return match
  }
  switch (primaryType(declared)) {
    case 'boolean': {
      if (typeof value === 'boolean') return value
      if (value === 'true' || value === 'True' || value === 1) return true
      if (value === 'false' || value === 'False' || value === 0) return false
      return value
    }
    case 'integer':
    case 'number': {
      if (typeof value === 'number') return value
      if (typeof value === 'string' && value.trim() !== '' && Number.isFinite(Number(value))) {
        return Number(value)
      }
      return value
    }
    case 'string': {
      if (typeof value === 'string') return value
      if (typeof value === 'number' || typeof value === 'boolean') return String(value)
      return value
    }
    case 'array': {
      if (Array.isArray(value)) return value
      // A single item where a list was asked for is a common near-miss.
      if (value !== undefined && value !== null) return [value]
      return value
    }
    default:
      return value
  }
}

/**
 * Bring model-supplied arguments as close to the schema as can be done without
 * guessing at intent. Unrecognized keys are dropped only when the schema
 * forbids extras, and required keys are never invented.
 */
export function repairToolArguments(
  raw: unknown,
  tool: Pick<AgentToolDefinition, 'inputSchema'>
): Record<string, unknown> {
  let value: unknown = raw

  // A JSON string, possibly double-encoded or fenced.
  for (let attempt = 0; attempt < 2 && typeof value === 'string'; attempt += 1) {
    const parsed = parseLooseJson(value)
    if (parsed === undefined) break
    value = parsed
  }

  const shape = schemaShape(tool.inputSchema)
  const declaredKeys = Object.keys(shape.properties)

  // A wrapper object around the real arguments, e.g. `{ input: { path } }`.
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    const entries = Object.entries(value as Record<string, unknown>)
    if (entries.length === 1) {
      const [key, inner] = entries[0]!
      const wrapped = WRAPPER_KEYS.includes(key) && !declaredKeys.includes(key)
      if (wrapped && inner && typeof inner === 'object' && !Array.isArray(inner)) {
        value = inner
      } else if (wrapped && typeof inner === 'string') {
        const parsed = parseLooseJson(inner)
        if (parsed && typeof parsed === 'object') value = parsed
      }
    }
  }

  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    // Nothing usable. A single required string argument is the one case where
    // a bare value has an unambiguous home.
    if (typeof raw === 'string' && shape.required.length === 1) {
      const key = shape.required[0]!
      if (primaryType(shape.properties[key]) === 'string') {
        return { [key]: raw }
      }
    }
    return {}
  }

  const source = value as Record<string, unknown>
  const repaired: Record<string, unknown> = {}

  // A single replacement given flat, in pi's or an older spelling, where the
  // schema asks for an `edits` list.
  if (declaredKeys.includes('edits') && source.edits === undefined) {
    const oldText = source.oldText ?? source.old_string ?? source.old_text
    const newText = source.newText ?? source.new_string ?? source.new_text
    if (typeof oldText === 'string' && typeof newText === 'string') {
      repaired.edits = [{ oldText, newText }]
    }
  }

  for (const [key, entry] of Object.entries(source)) {
    if (declaredKeys.includes(key)) {
      repaired[key] = coerceValue(entry, shape.properties[key])
    }
  }

  // Map aliases onto declared names that are still missing.
  for (const [canonical, aliases] of Object.entries(ARGUMENT_ALIASES)) {
    if (!declaredKeys.includes(canonical) || repaired[canonical] !== undefined) continue
    for (const alias of aliases) {
      if (source[alias] !== undefined) {
        repaired[canonical] = coerceValue(source[alias], shape.properties[canonical])
        break
      }
    }
  }

  // Keep unknown keys only when the schema tolerates them.
  if (shape.additionalProperties) {
    for (const [key, entry] of Object.entries(source)) {
      if (repaired[key] === undefined) repaired[key] = entry
    }
  }

  return repaired
}

function matchesSchemaType(value: unknown, expected: string): boolean {
  switch (expected) {
    case 'string':
      return typeof value === 'string'
    case 'number':
      return typeof value === 'number' && Number.isFinite(value)
    case 'integer':
      return typeof value === 'number' && Number.isInteger(value)
    case 'boolean':
      return typeof value === 'boolean'
    case 'array':
      return Array.isArray(value)
    case 'object':
      return typeof value === 'object' && value !== null && !Array.isArray(value)
    case 'null':
      return value === null
    default:
      return true
  }
}

function describeValueType(value: unknown): string {
  if (value === null) return 'null'
  if (Array.isArray(value)) return 'array'
  if (typeof value === 'number' && !Number.isFinite(value)) return String(value)
  return typeof value
}

/**
 * Validate repaired tool arguments against the tool's JSON Schema.
 * Returns a model-readable error string when invalid, or `null` when valid.
 */
export function validateToolArguments(
  args: Record<string, unknown>,
  tool: Pick<AgentToolDefinition, 'name' | 'inputSchema'>
): string | null {
  const shape = schemaShape(tool.inputSchema)

  for (const requiredKey of shape.required) {
    if (args[requiredKey] === undefined || args[requiredKey] === null) {
      return `Missing required argument \`${requiredKey}\` for tool \`${tool.name}\`.`
    }
  }

  for (const [key, value] of Object.entries(args)) {
    if (value === undefined) continue
    const prop = shape.properties[key]
    if (!prop) continue

    if (prop.type !== undefined) {
      const allowedTypes = Array.isArray(prop.type) ? prop.type : [prop.type]
      const ok = allowedTypes.some((expected) => matchesSchemaType(value, expected))
      if (!ok) {
        return `Invalid argument \`${key}\` for tool \`${tool.name}\`: expected ${allowedTypes.join(' | ')}, got ${describeValueType(value)}.`
      }
    }

    if (Array.isArray(prop.enum) && prop.enum.length > 0) {
      if (!prop.enum.includes(value)) {
        const choices = prop.enum.map((entry) => JSON.stringify(entry)).join(', ')
        return `Invalid argument \`${key}\` for tool \`${tool.name}\`: expected one of [${choices}], got ${JSON.stringify(value)}.`
      }
    }
  }

  return null
}

/** Human-readable note for the timeline when repair changed something. */
export function describeRepair(
  before: unknown,
  after: Record<string, unknown>
): string | undefined {
  const beforeJson = typeof before === 'string' ? before : JSON.stringify(before ?? {})
  const afterJson = JSON.stringify(after)
  if (beforeJson === afterJson) return undefined
  return `Arguments were repaired to match the tool schema.`
}
