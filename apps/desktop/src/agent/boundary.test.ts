import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join, relative } from 'node:path'
import { describe, expect, it } from 'vitest'

const AGENT_ROOT = join(__dirname)

function sourceFiles(directory: string): string[] {
  const entries = readdirSync(directory)
  return entries.flatMap((entry) => {
    const path = join(directory, entry)
    if (statSync(path).isDirectory()) return sourceFiles(path)
    return path.endsWith('.ts') ? [path] : []
  })
}

describe('agent daemon boundary', () => {
  const files = sourceFiles(AGENT_ROOT)

  it('routes brokered tool calls and model requests through the daemon client', () => {
    const executor = readFileSync(join(AGENT_ROOT, 'core/toolExecutor.ts'), 'utf8')
    expect(executor).toMatch(/broker\.execTool/)
    expect(executor).not.toMatch(/\bfetch\(/)

    for (const file of files) {
      const relativePath = relative(AGENT_ROOT, file).split('\\').join('/')
      if (relativePath === 'core/brokerClient.ts') continue
      if (relativePath.endsWith('.test.ts')) continue
      const source = readFileSync(file, 'utf8')
      expect(source, `${relativePath} must not call fetch directly`).not.toMatch(/\bfetch\(/)
    }
  })
})
