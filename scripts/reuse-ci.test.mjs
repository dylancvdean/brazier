import assert from 'node:assert/strict'
import test from 'node:test'
import { checksState, reuseCi, RELEASE_CHECKS } from './reuse-ci.mjs'

const sha = 'a'.repeat(40)
const success = RELEASE_CHECKS.map((name) => ({ name, conclusion: 'success' }))
const run = { id: 42, run_number: 1, run_attempt: 1, head_sha: sha, head_branch: 'master', event: 'push', html_url: 'https://github.com/owner/repo/actions/runs/42' }
const options = { repository: 'owner/repo', sha, token: 'test', log: () => {} }
const response = (body) => ({ ok: true, json: async () => body })

test('only the required jobs gate release; Windows can still be running', () => {
  assert.equal(checksState([...success, { name: 'Rust (windows-latest)', conclusion: null }]), true)
  assert.equal(checksState(success.slice(1)), false)
  assert.throws(() => checksState([{ name: 'rust', conclusion: 'failure' }]), /release refused/)
  assert.throws(() => checksState([{ name: 'rust', conclusion: 'skipped' }]), /release refused/)
})

test('uses standalone checks when only another commit or branch has CI', async () => {
  const fetcher = async () => response({ workflow_runs: [{ ...run, head_sha: 'b'.repeat(40) }, { ...run, head_branch: 'feature' }] })
  assert.equal(await reuseCi({ ...options, fetcher }), false)
})

test('waits for exact-commit checks and reuses their success', async () => {
  let polls = 0
  const fetcher = async (url) => url.includes('/workflows/') ? response({ workflow_runs: [run] }) : response({ jobs: ++polls === 1 ? [] : success })
  assert.equal(await reuseCi({ ...options, fetcher, sleep: async () => {} }), true)
  assert.equal(polls, 2)
})

test('fails instead of rebuilding around failed checks or an API error', async () => {
  const fetcher = async (url) => url.includes('/workflows/') ? response({ workflow_runs: [run] }) : response({ jobs: [{ name: 'rust', conclusion: 'failure' }] })
  await assert.rejects(reuseCi({ ...options, fetcher }), /release refused/)
  await assert.rejects(reuseCi({ ...options, fetcher: async () => ({ ok: false, status: 403 }) }), /403/)
})

test('bounds waiting even when a required job never starts', async () => {
  let time = 0
  const fetcher = async (url) => url.includes('/workflows/') ? response({ workflow_runs: [run] }) : response({ jobs: [] })
  await assert.rejects(reuseCi({ ...options, fetcher, now: () => time, timeoutMs: 100, sleep: async () => { time += 100 } }), /Timed out/)
})
