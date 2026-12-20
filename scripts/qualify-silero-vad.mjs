import { spawnSync } from 'node:child_process'
import path from 'node:path'
import process from 'node:process'

const root = path.resolve(import.meta.dirname, '..')
const result = spawnSync(
  'cargo',
  [
    'test',
    '--locked',
    '-p',
    'brazier',
    'domains::voice::silero::tests::synthetic_noise_corpus_meets_qualification_budgets',
    '--',
    '--nocapture',
    '--exact'
  ],
  { cwd: root, stdio: 'inherit' }
)

if (result.error) {
  process.stderr.write(`${result.error.message}\n`)
  process.exitCode = 1
} else if (result.status !== 0) {
  process.exitCode = result.status ?? 1
}
