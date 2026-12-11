import { appendFileSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

// These jobs cover every check that the release's standalone verify job runs.
// Optional platform jobs may still be running when the release proceeds.
export const RELEASE_CHECKS = ['rust', 'desktop (ubuntu-latest, false)', 'qualification-contracts']

export function checksState(jobs) {
  for (const name of RELEASE_CHECKS) {
    const job = jobs.find((job) => job.name === name)
    if (job?.conclusion && job.conclusion !== 'success') {
      throw new Error(`Required CI job ${name} concluded ${job.conclusion}; release refused.`)
    }
  }
  return RELEASE_CHECKS.every((name) => jobs.some((job) => job.name === name && job.conclusion === 'success'))
}

export async function reuseCi({ repository, sha, token, fetcher = fetch, sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)), now = Date.now, timeoutMs = 15 * 60_000, log = console.log }) {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repository) || !/^[a-f0-9]{40}$/.test(sha)) throw new Error('Invalid repository or release commit.')
  const request = async (path) => {
    const response = await fetcher(`https://api.github.com/repos/${repository}/${path}`, {
      headers: { Authorization: `Bearer ${token}`, Accept: 'application/vnd.github+json', 'X-GitHub-Api-Version': '2022-11-28' },
      signal: AbortSignal.timeout(30_000)
    })
    if (!response.ok) throw new Error(`GitHub Actions lookup failed (${response.status}).`)
    return response.json()
  }
  const listing = await request(`actions/workflows/ci.yml/runs?head_sha=${sha}&event=push&per_page=100`)
  const runs = listing.workflow_runs.filter((run) => run.head_sha === sha && run.head_branch === 'master' && run.event === 'push')
  runs.sort((a, b) => b.run_number - a.run_number || b.run_attempt - a.run_attempt)
  const run = runs[0]
  if (!run) {
    log('No master CI run exists for this exact commit; running standalone release verification.')
    return false
  }
  const deadline = now() + timeoutMs
  while (now() < deadline) {
    const jobs = []
    for (let page = 1; ; page++) {
      const result = await request(`actions/runs/${run.id}/jobs?filter=latest&per_page=100&page=${page}`)
      jobs.push(...result.jobs)
      if (result.jobs.length < 100) break
    }
    if (checksState(jobs)) {
      log(`Reusing successful exact-commit CI checks: ${run.html_url}`)
      return true
    }
    log(`Waiting for required CI checks on ${sha.slice(0, 12)} (${run.html_url}).`)
    await sleep(15_000)
  }
  throw new Error('Timed out waiting for exact-commit CI checks. Rerun CI and retry this release.')
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const reused = await reuseCi({ repository: process.env.GITHUB_REPOSITORY, sha: process.env.RELEASE_COMMIT, token: process.env.GH_TOKEN })
  appendFileSync(process.env.GITHUB_OUTPUT, `reused=${reused}\n`)
}
