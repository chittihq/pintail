import { afterEach, beforeEach, expect, test } from 'bun:test'
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import {
  beginShard, type GateRun, openRun, readRun, RECORD_PATH, sealShard, shardToken, type ShardRecord, validationRunSince, verifyShards,
} from './shard-provenance.ts'

let root = ''
let repo = ''
let out = ''

function write(base: string, path: string, text: string) {
  mkdirSync(dirname(join(base, path)), { recursive: true })
  writeFileSync(join(base, path), text)
}

function git(...args: string[]) {
  const child = Bun.spawnSync(['git', '-c', 'user.name=t', '-c', 'user.email=t@example.com', ...args], { cwd: repo })
  if (child.exitCode !== 0) throw new Error(child.stderr.toString())
}

function commit(message: string) {
  git('add', '-A')
  git('commit', '-q', '-m', message)
}

/// What validate.ts leaves behind, reduced to what a shard reads.
function validated(name: string, stages: Record<string, string>, gateShard?: string, startedAt = new Date().toISOString()) {
  const head = Bun.spawnSync(['git', 'rev-parse', 'HEAD'], { cwd: repo }).stdout.toString().trim()
  write(repo, `validate-out/runs/${name}/run.json`, JSON.stringify({
    run: name, commit: head, startedAt, gateShard, stages: Object.entries(stages).map(([stage, verdict]) => ({ name: stage, verdict })),
  }))
}

/// Runs one shard in the repository and unpacks what it ships.
function shard(run: GateRun, name: string, stages: Record<string, string>, ledger: string, exit = 0): ShardRecord {
  beginShard(repo, run.runId, run.profile, name, {})
  validated(`${name}-${stages[Object.keys(stages)[0]]}`, stages, shardToken(run.runId, name))
  write(repo, ledger, `measured by ${name} ${crypto.randomUUID()}`)
  const record = sealShard(repo, exit)
  for (const path of [RECORD_PATH, ...Object.keys(record.files)]) {
    mkdirSync(dirname(join(out, name, path)), { recursive: true })
    cpSync(join(repo, path), join(out, name, path))
  }
  git('checkout', '-q', '--', '.')
  git('clean', '-fdq')
  return record
}

const EXPECTED = [
  { name: 'e2e', stages: ['e2e'], evidence: ['ledgers/e2e.md'] },
  { name: 'oracle', stages: ['oracle'], evidence: ['ledgers/oracle.md'] },
]
const verify = (run: GateRun) => verifyShards(run, EXPECTED, (name) => join(out, name))

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'pintail-provenance-'))
  repo = join(root, 'repo')
  out = join(root, 'out')
  mkdirSync(repo)
  for (const file of ['release-manifest.ts', 'validate.ts', 'shard-provenance.ts']) write(repo, `scripts/${file}`, file)
  write(repo, '.gitignore', 'validate-out/\n')
  write(repo, 'ledgers/e2e.md', 'banked')
  write(repo, 'ledgers/oracle.md', 'banked')
  git('init', '-q')
  commit('base')
})
afterEach(() => rmSync(root, { recursive: true, force: true }))

test('shards of one run and commit verify', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  shard(run, 'oracle', { oracle: 'PASS' }, 'ledgers/oracle.md')
  expect(verify(run)).toEqual([])
  expect(readRun(out)).toEqual(run)
})

test('a shard rerun on a later commit does not join the run', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  write(repo, 'lockfile', 'moved')
  commit('a change confined to a lockfile')
  // The driver refuses to rejoin, and a shard that ran anyway is caught.
  expect(() => openRun(repo, 'rc', out, true)).toThrow('commit is')
  shard(run, 'oracle', { oracle: 'PASS' }, 'ledgers/oracle.md')
  const problems = verify(run)
  expect(problems).toHaveLength(1)
  expect(problems[0]).toStartWith('shard oracle: commit is')
})

test('a shard can be rerun while the commit stands', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  expect(openRun(repo, 'rc', out, true)).toEqual(run)
  expect(() => openRun(repo, 'stable', out, true)).toThrow('profile is')
  expect(() => openRun(repo, 'rc', join(root, 'empty'), true)).toThrow('no run here')
})

test('a shard left over from another run is refused', () => {
  const earlier = openRun(repo, 'rc', out, false)
  shard(earlier, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'oracle', { oracle: 'PASS' }, 'ledgers/oracle.md')
  expect(verify(run)).toEqual([`shard e2e: runId is ${earlier.runId}, the run's is ${run.runId}`])
})

test('a changed release definition is refused', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  shard(run, 'oracle', { oracle: 'PASS' }, 'ledgers/oracle.md')
  expect(verify({ ...run, manifestDigest: 'other' }).filter((p) => p.includes('manifestDigest is'))).toHaveLength(2)
})

test('failed, missing and stale stage verdicts are refused', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'FAIL' }, 'ledgers/e2e.md', 1)
  // The box was forked with an older passing report; this shard's own
  // validation run never started.
  const token = shardToken(run.runId, 'oracle')
  validated('left-over', { oracle: 'PASS' }, token, '2020-01-01T00:00:00.000Z')
  beginShard(repo, run.runId, 'rc', 'oracle', {})
  // Nor does a run somebody else starts beside it lend it a verdict.
  validated('someone-else', { oracle: 'PASS' })
  validated('another-shard', { oracle: 'PASS' }, shardToken(run.runId, 'unit'))
  expect(validationRunSince(repo, new Date(Date.now() - 60_000).toISOString(), token)).toBeUndefined()
  const record = sealShard(repo, 0)
  expect(record.stages).toEqual({})
  write(join(out, 'oracle'), RECORD_PATH, JSON.stringify(record))
  expect(verify(run)).toEqual([
    'shard e2e: sealed with exit 1',
    'shard e2e: e2e ended FAIL',
    'shard oracle: oracle has no verdict',
    'shard oracle: ledgers/oracle.md was not written by this run',
  ])
})

test('evidence that is not what the shard sealed is refused', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  shard(run, 'oracle', { oracle: 'PASS' }, 'ledgers/oracle.md')
  write(join(out, 'e2e'), 'ledgers/e2e.md', 'edited afterwards')
  write(join(out, 'e2e'), 'ledgers/extra.md', 'slipped in')
  rmSync(join(out, 'oracle', 'ledgers/oracle.md'))
  expect(verify(run)).toEqual([
    'shard e2e: ledgers/e2e.md is not the file it sealed',
    'shard e2e: ledgers/extra.md was shipped but not sealed',
    'shard oracle: ledgers/oracle.md was sealed but not shipped',
  ])
})

test('source edited under a running stage is refused', () => {
  const run = openRun(repo, 'rc', out, false)
  beginShard(repo, run.runId, 'rc', 'e2e', {})
  validated('e2e', { e2e: 'PASS' }, shardToken(run.runId, 'e2e'))
  write(repo, 'ledgers/e2e.md', 'measured')
  write(repo, 'scripts/validate.ts', 'edited')
  const record = sealShard(repo, 0)
  for (const path of [RECORD_PATH, ...Object.keys(record.files)]) {
    mkdirSync(dirname(join(out, 'e2e', path)), { recursive: true })
    cpSync(join(repo, path), join(out, 'e2e', path))
  }
  expect(verifyShards(run, [EXPECTED[0]], (name) => join(out, name)))
    .toEqual(['shard e2e: scripts/validate.ts changed while its stages ran and is not evidence they write'])
})

test('a tracked file deleted under a running stage is refused', () => {
  const run = openRun(repo, 'rc', out, false)
  beginShard(repo, run.runId, 'rc', 'e2e', {})
  validated('e2e', { e2e: 'PASS' }, shardToken(run.runId, 'e2e'))
  write(repo, 'ledgers/e2e.md', 'measured')
  rmSync(join(repo, 'ledgers/oracle.md'))
  sealShard(repo, 0)
  for (const path of [RECORD_PATH, 'ledgers/e2e.md']) {
    mkdirSync(dirname(join(out, 'e2e', path)), { recursive: true })
    cpSync(join(repo, path), join(out, 'e2e', path))
  }
  expect(verifyShards(run, [EXPECTED[0]], (name) => join(out, name))).toEqual([
    'shard e2e: ledgers/oracle.md was sealed but not shipped',
    'shard e2e: ledgers/oracle.md changed while its stages ran and is not evidence they write',
  ])
})

test('a step that wrote none of its evidence did not run', () => {
  const run = openRun(repo, 'stable', out, false)
  beginShard(repo, run.runId, 'stable', 'tpch', {})
  sealShard(repo, 0)
  mkdirSync(dirname(join(out, 'tpch', RECORD_PATH)), { recursive: true })
  cpSync(join(repo, RECORD_PATH), join(out, 'tpch', RECORD_PATH))
  const tpch = { name: 'tpch', stages: [], evidence: ['ledgers'] }
  const verify = (shard: typeof tpch & { mayStand?: string[] }) => verifyShards(run, [shard], (name) => join(out, name))
  expect(verify(tpch)).toEqual(['shard tpch: ledgers was not written by this run'])
  expect(verify({ ...tpch, mayStand: ['ledgers'] })).toEqual([])
})

test('a shard refuses settings inherited from a reproduction', () => {
  const run = openRun(repo, 'rc', out, false)
  const env = { PATH: '/bin', PINTAIL_DASHBOARD_PREBUILT: '1', PINTAIL_UPGRADE_IMAGE: 'old', MTR_LOCAL_DIR: 'cases' }
  expect(() => beginShard(repo, run.runId, 'rc', 'upgrade', env)).toThrow('unset MTR_LOCAL_DIR, PINTAIL_UPGRADE_IMAGE')
})

test('a dirty tree and a missing record are refused', () => {
  const run = openRun(repo, 'rc', out, false)
  write(repo, 'ledgers/e2e.md', 'local edit')
  expect(() => openRun(repo, 'rc', out, false)).toThrow('uncommitted changes')
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  expect(verify(run)).toEqual(['shard e2e: its tree was not clean when it started', 'shard oracle: no provenance record'])
})

test('a commit that moves under a running shard cannot be sealed, and a new shard drops the old record', () => {
  const run = openRun(repo, 'rc', out, false)
  shard(run, 'e2e', { e2e: 'PASS' }, 'ledgers/e2e.md')
  expect(JSON.parse(readFileSync(join(repo, RECORD_PATH), 'utf8')).shard).toBe('e2e')
  beginShard(repo, run.runId, 'rc', 'oracle', {})
  expect(existsSync(join(repo, RECORD_PATH))).toBe(false)
  write(repo, 'later', 'x')
  commit('moved')
  expect(() => sealShard(repo, 0)).toThrow('the commit moved')
})
