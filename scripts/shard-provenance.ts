/// Where a gate shard's evidence came from, and the check that a set of
/// shards is one run of one commit.
///
/// A fan-out opens a run (`openRun`), every shard records what it is about
/// to judge before its stages start (`beginShard`) and seals what it found
/// afterwards (`sealShard`), and `verifyShards` refuses the whole collection
/// unless every record names the same run, commit and release manifest, and
/// every shipped file is the one its shard sealed. Exit codes and archives
/// alone cannot tell a shard rerun on newer code from the run it joined.

import { createHash, randomUUID } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { join, relative } from 'node:path'

/// What the fan-out driver writes beside its shards' output.
export interface GateRun {
  runId: string
  profile: string
  commit: string
  manifestDigest: string
  openedAt: string
}

/// What a shard ships as `validate-out/shard-provenance.json`.
export interface ShardRecord {
  runId: string
  profile: string
  shard: string
  commit: string
  /// Nothing tracked was modified and nothing untracked was present when the
  /// stages started.
  cleanTree: boolean
  manifestDigest: string
  startedAt: string
  sealedAt: string
  exitCode: number
  /// Verdict per stage, from the validation run this shard started. Empty
  /// when it started none.
  stages: Record<string, string>
  /// SHA-256 of every file the shard wrote or changed, by repository path.
  files: Record<string, string>
}

/// What validate.ts writes as `run.json` in its run directory.
export interface ValidationRun {
  run: string
  commit: string
  startedAt: string
  stages: { name: string; verdict: string }[]
  /// `<run id>/<shard>` of the gate shard that started it, from GATE_SHARD.
  gateShard?: string
}

export interface ExpectedShard {
  name: string
  /// Stages that must each have passed; for a step outside validate.ts, none.
  stages: string[]
  /// Files and directories its stages bank. It may ship nothing else: a
  /// source file edited under a running stage would arrive as one more.
  evidence: string[]
  /// Evidence a passing shard may leave as the commit has it.
  mayStand?: string[]
}

/// Names the shard a validation run belongs to, so another run on the same
/// checkout cannot lend it a verdict.
export const GATE_SHARD = 'PINTAIL_GATE_SHARD'

/// Variables that select, narrow or redirect what a harness does. One left
/// over from a reproduction makes a stage judge something else and say PASS.
const HARNESS_VARIABLE = /^(PINTAIL|MTR|BENCHMARK|E2E|CHAOS|VALIDATE)_/
const HARMLESS_VARIABLES = new Set(['PINTAIL_DASHBOARD_PREBUILT', GATE_SHARD])

export const harnessVariables = (env: Record<string, string | undefined>): string[] =>
  Object.keys(env).filter((name) => HARNESS_VARIABLE.test(name) && !HARMLESS_VARIABLES.has(name)).sort()

export const shardToken = (runId: string, shard: string) => `${runId}/${shard}`

export const RECORD_PATH = 'validate-out/shard-provenance.json'
const BEGIN_PATH = 'validate-out/shard-begin.json'
const RUN_FILE = 'run.json'

const sha256 = (data: string | Buffer) => createHash('sha256').update(data).digest('hex')

function git(repository: string, ...args: string[]): string {
  const child = Bun.spawnSync(['git', ...args], { cwd: repository, stdout: 'pipe', stderr: 'pipe' })
  if (child.exitCode !== 0) throw new Error(`git ${args.join(' ')} failed: ${child.stderr.toString().trim()}`)
  return child.stdout.toString()
}

export const headCommit = (repository: string) => git(repository, 'rev-parse', 'HEAD').trim()

/// Paths git reports as changed or untracked. `validate-out/` is ignored by
/// the repository, so a run's own reports never count.
export function changedPaths(repository: string): string[] {
  const entries = git(repository, 'status', '--porcelain', '-z', '--untracked-files=all', '--no-renames').split('\0')
  return entries.filter(Boolean).map((entry) => entry.slice(3))
}

/// The release definition a gate ran under: the manifest, the stage
/// definitions and this check.
export function manifestDigest(repository: string): string {
  const hash = createHash('sha256')
  for (const file of ['release-manifest.ts', 'validate.ts', 'shard-provenance.ts']) {
    hash.update(`${file}\0`).update(readFileSync(join(repository, 'scripts', file))).update('\0')
  }
  return hash.digest('hex')
}

/// Opens a run in `out`, or, to rerun some of its shards, rejoins the one
/// already there. Rejoining is refused once the commit or the release
/// definition has moved: those shards would be judging something else.
export function openRun(repository: string, profile: string, out: string, rejoin: boolean): GateRun {
  const path = join(out, RUN_FILE)
  const current = { profile, commit: headCommit(repository), manifestDigest: manifestDigest(repository) }
  const dirty = changedPaths(repository)
  if (dirty.length) throw new Error(`the tree has uncommitted changes, so no commit describes this run: ${dirty.slice(0, 5).join(', ')}`)
  if (rejoin) {
    if (!existsSync(path)) throw new Error(`${path} is missing: there is no run here to rerun shards of`)
    const run = JSON.parse(readFileSync(path, 'utf8')) as GateRun
    for (const key of ['profile', 'commit', 'manifestDigest'] as const) {
      if (run[key] !== current[key]) {
        throw new Error(`this run's ${key} is ${run[key]}, now ${current[key]}: rerun every shard in a new directory`)
      }
    }
    return run
  }
  const run: GateRun = { runId: randomUUID(), ...current, openedAt: new Date().toISOString() }
  mkdirSync(out, { recursive: true })
  writeFileSync(path, `${JSON.stringify(run, null, 2)}\n`)
  return run
}

export function readRun(out: string): GateRun | undefined {
  const path = join(out, RUN_FILE)
  return existsSync(path) ? (JSON.parse(readFileSync(path, 'utf8')) as GateRun) : undefined
}

type Begun = Pick<ShardRecord, 'runId' | 'profile' | 'shard' | 'commit' | 'cleanTree' | 'manifestDigest' | 'startedAt'>

/// Before the stages start: what is about to be judged.
export function beginShard(
  repository: string,
  runId: string,
  profile: string,
  shard: string,
  env: Record<string, string | undefined> = process.env,
): Begun {
  const inherited = harnessVariables(env)
  if (inherited.length) throw new Error(`a gate shard decides its own settings; unset ${inherited.join(', ')}`)
  const begun: Begun = {
    runId,
    profile,
    shard,
    commit: headCommit(repository),
    cleanTree: changedPaths(repository).length === 0,
    manifestDigest: manifestDigest(repository),
    startedAt: new Date().toISOString(),
  }
  mkdirSync(join(repository, 'validate-out'), { recursive: true })
  // A box forked from an earlier one carries that one's record.
  rmSync(join(repository, RECORD_PATH), { force: true })
  writeFileSync(join(repository, BEGIN_PATH), JSON.stringify(begun))
  return begun
}

/// The validation run this shard started. A box forked from an earlier one
/// still holds that one's reports, and the newest of those is not evidence
/// for a shard whose own run never started; nor is a run someone else started
/// beside it.
export function validationRunSince(repository: string, startedAt: string, gateShard: string): ValidationRun | undefined {
  const runs = join(repository, 'validate-out', 'runs')
  if (!existsSync(runs)) return undefined
  const since = Date.parse(startedAt)
  return readdirSync(runs)
    .map((name) => join(runs, name, RUN_FILE))
    .filter((path) => existsSync(path))
    .map((path) => JSON.parse(readFileSync(path, 'utf8')) as ValidationRun)
    .filter((run) => Date.parse(run.startedAt) >= since && run.gateShard === gateShard)
    .sort((a, b) => Date.parse(b.startedAt) - Date.parse(a.startedAt))[0]
}

/// After the stages: what they found, and the files that say so.
export function sealShard(repository: string, exitCode: number): ShardRecord {
  const begun = JSON.parse(readFileSync(join(repository, BEGIN_PATH), 'utf8')) as Begun
  const commit = headCommit(repository)
  if (commit !== begun.commit) throw new Error(`the commit moved from ${begun.commit} to ${commit} while the shard ran`)
  const validation = validationRunSince(repository, begun.startedAt, shardToken(begun.runId, begun.shard))
  if (validation && validation.commit !== commit) {
    throw new Error(`validation run ${validation.run} judged ${validation.commit}, the shard is at ${commit}`)
  }
  const files = Object.fromEntries(
    changedPaths(repository)
      .sort()
      // A deleted file cannot be shipped, so sealing it fails the shard: a
      // stage has no business deleting what the commit holds.
      .map((path) => [path, existsSync(join(repository, path)) ? sha256(readFileSync(join(repository, path))) : 'deleted']),
  )
  const record: ShardRecord = {
    ...begun,
    sealedAt: new Date().toISOString(),
    exitCode,
    stages: Object.fromEntries((validation?.stages ?? []).map((stage) => [stage.name, stage.verdict])),
    files,
  }
  writeFileSync(join(repository, RECORD_PATH), `${JSON.stringify(record, null, 2)}\n`)
  return record
}

/// Every file under `root`, as repository paths, without the shard's reports.
/// A link counts as shipped and then fails: what it names is not evidence.
function shippedFiles(root: string): string[] {
  return readdirSync(root, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) => relative(root, join(entry.parentPath, entry.name)))
    .filter((path) => !path.startsWith('validate-out/'))
    .sort()
}

/// Everything wrong with calling these unpacked shards one passing run.
/// `directory` maps a shard's name to where its archive was unpacked.
export function verifyShards(
  run: GateRun,
  expected: ExpectedShard[],
  directory: (shard: string) => string,
): string[] {
  const problems: string[] = []
  for (const shard of expected) {
    const fail = (message: string) => problems.push(`shard ${shard.name}: ${message}`)
    const root = directory(shard.name)
    const path = join(root, RECORD_PATH)
    if (!existsSync(path)) {
      fail('no provenance record')
      continue
    }
    const record = JSON.parse(readFileSync(path, 'utf8')) as ShardRecord
    if (record.shard !== shard.name) fail(`its record is for shard ${record.shard}`)
    for (const key of ['runId', 'profile', 'commit', 'manifestDigest'] as const) {
      if (record[key] !== run[key]) fail(`${key} is ${record[key]}, the run's is ${run[key]}`)
    }
    if (record.cleanTree !== true) fail('its tree was not clean when it started')
    if (record.exitCode !== 0) fail(`sealed with exit ${record.exitCode}`)
    for (const stage of shard.stages) {
      const verdict = record.stages[stage]
      if (verdict !== 'PASS') fail(`${stage} ${verdict ? `ended ${verdict}` : 'has no verdict'}`)
    }
    const shipped = shippedFiles(root)
    for (const file of shipped) {
      if (!lstatSync(join(root, file)).isFile()) fail(`${file} is not a regular file`)
      else if (!(file in record.files)) fail(`${file} was shipped but not sealed`)
      else if (sha256(readFileSync(join(root, file))) !== record.files[file]) fail(`${file} is not the file it sealed`)
    }
    for (const file of Object.keys(record.files)) {
      if (!shipped.includes(file)) fail(`${file} was sealed but not shipped`)
      if (!shard.evidence.some((path) => file === path || file.startsWith(`${path}/`))) {
        fail(`${file} changed while its stages ran and is not evidence they write`)
      }
    }
    // A step without a stage verdict is known to have run only by what it
    // wrote; the rest would bank an earlier run's file as this one's.
    for (const path of shard.evidence) {
      const written = Object.keys(record.files).some((file) => file === path || file.startsWith(`${path}/`))
      if (!written && !shard.mayStand?.includes(path)) fail(`${path} was not written by this run`)
    }
  }
  return problems
}
