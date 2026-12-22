/// The release definition: what each gate profile runs, how the boat fan-out
/// splits it into shards, and which evidence files each stage must leave
/// behind to be banked. Everything that used to restate this - the profile
/// lists in scripts/validate.ts, the shard list of the fan-out driver, the
/// banking commands of scripts/release-chain.sh - reads it from here, so a
/// stage added to a profile cannot be silently missing from the shards or
/// the bank.
///
///   bun run scripts/release-manifest.ts shards <profile>
///       one `name:spec` line per fan-out shard (spec as shard drivers take
///       it: a stage list, or `cmd=<command>`)
///   bun run scripts/release-manifest.ts bank-groups <profile>
///       one `subject<TAB>file file ...` line per bank commit
///   bun run scripts/release-manifest.ts open-run <profile> <out> [--rejoin]
///       before a fan-out: name the run, its commit and this definition in
///       <out>/run.json; --rejoin reruns shards of the run already there and
///       is refused once either has moved
///   bun run scripts/release-manifest.ts begin-shard <run-id> <profile> <shard>
///   bun run scripts/release-manifest.ts seal-shard <exit-code>
///       on a shard's box, before and after its stages
///   bun run scripts/release-manifest.ts collect <profile> <fanout-out-dir>
///       after a fan-out: unpack every shard's output, prove the shards are
///       one passing run of this commit, merge the sharded ledgers and copy
///       the evidence into this tree. Nothing is copied when any check fails
///   bun run scripts/release-manifest.ts describe <profile>
///       the profile's stages, shards and evidence, for a release checklist

import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, cpSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { beginShard, changedPaths, harnessVariables, headCommit,manifestDigest, openRun, readRun, sealShard, verifyShards } from './shard-provenance.ts'

export interface Profile {
  /// Stages this profile runs, in declared order.
  stages: string[]
  /// What passing it entitles the runner to claim.
  claim: string
  /// Anything a reader of the report must know that the stage list does not
  /// say - notably which gates are deliberately absent.
  caveats: string[]
}

const RC_STAGES = [
  'fmt', 'typecheck', 'unit', 'parser-corpus', 'oracle', 'parity-replay', 'mtr', 'mtr-replica',
  'e2e', 'e2e-mysql80', 'migrations', 'mysql-live', 'upgrade','browser', 'compose', 'bi-clients',
]

/// The owner's release policy, written down. A run says which of these it
/// is claiming; anything else is a subset and reports itself as one.
///
/// The lists are cumulative on purpose: rc is development plus the
/// differential gates, stable is rc plus recovery faults and the measured
/// gates. A profile that dropped a cheaper check would let a heavier gate
/// pass over something the fast loop had already caught; `check()` below
/// refuses a manifest where that happens.
export const PROFILES: Record<string, Profile> = {
  /// The end-of-todo local gate: everything that needs no Docker host, so
  /// it can run beside other work and on a laptop with no link up.
  development: {
    stages: ['fmt', 'typecheck', 'unit', 'parser-corpus'],
    claim: 'the code compiles, lints, typechecks and passes its unit tests',
    caveats: [
      'No differential gate: nothing here compares Pintail against MySQL.',
      'No measured evidence: benchmark and acceptance numbers are untouched.',
    ],
  },
  /// The release-candidate gate. Bench evidence deliberately stays at the
  /// previous stable's bank, so the freshness gate is absent by design
  /// rather than by omission.
  rc: {
    stages: RC_STAGES,
    claim: 'rc correctness gates passed, on both MySQL majors the release claims to cover, schema migrations and upgrades from released versions included',
    caveats: [
      'Benchmark evidence is NOT regenerated: an rc ships the previous',
      'stable release\'s numbers, so the freshness gate is not part of this',
      'profile. Bank the evidence scripts/release-manifest.ts lists for it.',
      'The additional recovery fault matrix runs in the stable profile only.',
    ],
  },
  /// The full release gate. Run by scripts/release-chain.sh, which banks
  /// the evidence this profile produces and then proves freshness and
  /// acceptance on the banked tree - the one order in which the freshness
  /// gate can pass.
  stable: {
    stages: [...RC_STAGES, 'recovery', 'bench', 'accept'],
    claim: 'every correctness gate passed and the measured evidence was regenerated',
    caveats: [
      'This profile PRODUCES the evidence; it does not date it. The banked',
      'evidence is proven current by the closing pass',
      '`--stages=fmt,freshness,accept`, which scripts/release-chain.sh runs',
      'after committing the artifacts. A stable release is not gated until',
      'that pass is green too.',
    ],
  },
}

/// Stages that belong to no profile, and why - so a report can say
/// "absent by design" instead of leaving a reader to wonder whether the
/// gate forgot them.
export const UNPROFILED: Record<string, string> = {
  freshness: 'runs after banking, in the release chain\'s closing pass',
  soak: 'opt-in: hours, by design',
  memsoak: 'opt-in: hours, by design',
}

/// A step a profile needs that is not a validate.ts stage. TPC-H has no
/// stage of its own; the release chain runs it beside the stable profile.
export const EXTRA_STEPS: Record<string, { command: string; evidence: string[] }> = {
  tpch: { command: 'bun run benchmark/run-tpch.ts', evidence: ['benchmark/workloads/tpch-v1/results'] },
}

/// What a stage leaves behind that a release banks. A stage absent here
/// produces no tracked evidence (its verdict is in the run report only).
/// `merge` names how n shards of one stage combine into one ledger.
export const EVIDENCE: Record<string, { files: string[]; merge?: 'mtr-replica' }> = {
  oracle: { files: ['tests/sqllogic/results-oracle.json'] },
  mtr: { files: ['tests/mtr/results.json', 'tests/mtr/results.md', 'tests/mtr/results-mariadb.json', 'tests/mtr/results-mariadb.md'] },
  'mtr-replica': { files: ['tests/mtr/results-replica.json', 'tests/mtr/results-replica.md'], merge: 'mtr-replica' },
  e2e: { files: ['tests/e2e/results.json', 'tests/e2e/results.md'] },
  'e2e-mysql80': { files: ['tests/e2e/results-mysql80.json', 'tests/e2e/results-mysql80.md'] },
  migrations: { files: ['tests/e2e/results-migrations.md'] },
  recovery: { files: ['tests/e2e/results-recovery.md'] },
  bench: { files: ['benchmark/results.json', 'benchmark/results.md', 'benchmark/mysql-baseline.json'] },
  accept: { files: ['benchmark/workloads/commerce-production-v1/results'] },
}

/// The one evidence file a passing shard may leave unchanged: the bench reuses
/// a MySQL baseline measured on the same data and host.
const MAY_STAND = ['benchmark/mysql-baseline.json']

/// The bank commits, in order: each stage's evidence under one subject.
/// The parity refresh and the README table are derived from banked files
/// and stay in the release chain.
export const BANK_SUBJECTS: Record<string, string> = {
  e2e: 'test(e2e): bank the differential gate',
  'e2e-mysql80': 'test(e2e): bank the mysql80 leg',
  migrations: 'test(e2e): bank the schema migrations gate',
  oracle: 'test(oracle): bank the fixed MySQL corpus',
  recovery: 'test(recovery): bank the recovery suite',
  mtr: 'test(mtr): bank the MySQL and MariaDB suites',
  'mtr-replica': 'test(mtr): bank the replicated MySQL suite',
  bench: 'perf(bench): bank the analytical benchmark',
  tpch: 'perf(bench): bank the TPC-H workload',
  accept: 'perf(bench): bank the production workload',
}

export interface Shard {
  name: string
  stages: string[]
  env?: Record<string, string>
  /// A step outside validate.ts (EXTRA_STEPS).
  extra?: string
}

const MTR_REPLICA_SHARDS = 6

const RC_SHARDS: Shard[] = [
  { name: 'lint', stages: ['fmt', 'typecheck', 'parser-corpus'] },
  { name: 'unit', stages: ['unit'] },
  { name: 'oracle', stages: ['oracle'] },
  { name: 'mtr', stages: ['mtr'] },
  { name: 'e2e', stages: ['e2e'] },
  { name: 'e2e80', stages: ['e2e-mysql80'] },
  { name: 'migr', stages: ['migrations', 'mysql-live'] },
  { name: 'upgrade', stages: ['upgrade'] },
  { name: 'browser', stages: ['browser', 'bi-clients'] },
  { name: 'compose', stages: ['compose'] },
  { name: 'parity', stages: ['parity-replay'] },
  ...Array.from({ length: MTR_REPLICA_SHARDS }, (_, i) => ({
    name: `mtrr${i + 1}`,
    stages: ['mtr-replica'],
    env: { MTR_REPLICA_SHARD: `${i + 1}/${MTR_REPLICA_SHARDS}` },
  })),
]

/// How the boat fan-out splits each profile: one box per shard. Shards that
/// measure (bench, accept, tpch) get a box to themselves by construction.
export const SHARDS: Record<string, Shard[]> = {
  rc: RC_SHARDS,
  stable: [
    ...RC_SHARDS,
    { name: 'recovery', stages: ['recovery'] },
    { name: 'bench', stages: ['bench'] },
    { name: 'accept', stages: ['accept'] },
    { name: 'tpch', stages: [], extra: 'tpch' },
  ],
  close: [{ name: 'close', stages: ['fmt', 'freshness', 'accept'] }],
}

/// The extra steps a profile carries beside its stages.
const PROFILE_EXTRAS: Record<string, string[]> = { stable: ['tpch'] }

/// Refuses a manifest that contradicts itself: a profile stage no shard
/// runs, a shard stage outside its profile, a profile that is not a
/// superset of the one below it, or an evidence entry with no bank subject.
export function check(knownStages: string[]): string[] {
  const problems: string[] = []
  const known = new Set(knownStages)
  for (const [name, profile] of Object.entries(PROFILES)) {
    for (const stage of profile.stages) if (!known.has(stage)) problems.push(`profile ${name}: unknown stage ${stage}`)
  }
  const order = ['development', 'rc', 'stable']
  for (let i = 1; i < order.length; i++) {
    const lower = PROFILES[order[i - 1]].stages
    const upper = new Set(PROFILES[order[i]].stages)
    for (const stage of lower) if (!upper.has(stage)) problems.push(`profile ${order[i]} drops ${stage} from ${order[i - 1]}`)
  }
  for (const [name, shards] of Object.entries(SHARDS)) {
    const covered = new Set(shards.flatMap((s) => s.stages))
    const extras = new Set(shards.flatMap((s) => (s.extra ? [s.extra] : [])))
    const profile = PROFILES[name]
    if (profile) {
      for (const stage of profile.stages) if (!covered.has(stage)) problems.push(`shards ${name}: no shard runs ${stage}`)
      for (const stage of covered) if (!profile.stages.includes(stage)) problems.push(`shards ${name}: ${stage} is not in the profile`)
      for (const extra of PROFILE_EXTRAS[name] ?? []) if (!extras.has(extra)) problems.push(`shards ${name}: no shard runs ${extra}`)
    }
    for (const stage of covered) if (!known.has(stage)) problems.push(`shards ${name}: unknown stage ${stage}`)
    const names = shards.map((s) => s.name)
    if (new Set(names).size !== names.length) problems.push(`shards ${name}: duplicate shard names`)
  }
  for (const stage of Object.keys(EVIDENCE)) {
    if (!known.has(stage)) problems.push(`evidence: unknown stage ${stage}`)
    if (!BANK_SUBJECTS[stage]) problems.push(`evidence: ${stage} has no bank subject`)
  }
  for (const extra of Object.keys(EXTRA_STEPS)) if (!BANK_SUBJECTS[extra]) problems.push(`evidence: ${extra} has no bank subject`)
  return problems
}

/// The evidence a run of `profile` must produce, grouped per bank commit.
export function bankGroups(profile: string): { key: string; subject: string; files: string[] }[] {
  const keys = [...PROFILES[profile].stages, ...(PROFILE_EXTRAS[profile] ?? [])]
  return Object.keys(BANK_SUBJECTS)
    .filter((key) => keys.includes(key))
    .map((key) => ({ key, subject: BANK_SUBJECTS[key], files: EVIDENCE[key]?.files ?? EXTRA_STEPS[key]?.evidence ?? [] }))
    .filter((group) => group.files.length > 0)
}

function shardSpec(shard: Shard): string {
  if (shard.extra) return `cmd=${EXTRA_STEPS[shard.extra].command}`
  const stages = shard.stages.join(',')
  if (!shard.env) return stages
  const env = Object.entries(shard.env).map(([k, v]) => `${k}=${v}`).join(' ')
  return `cmd=${env} bun run scripts/validate.ts --stages=${stages}`
}

const repository = resolve(import.meta.dir, '..')

async function run(args: string[], env: Record<string, string> = {}, cwd = repository): Promise<void> {
  // Without the caller's harness settings: a MTR_LOCAL_DIR left over from a
  // reproduction sent the merged ledger elsewhere, and collect said success.
  const inherited = Object.fromEntries(Object.entries(process.env).filter(([name]) => !harnessVariables({ [name]: '' }).length))
  const child = Bun.spawn(args, { cwd, env: { ...inherited, ...env }, stdout: 'inherit', stderr: 'inherit' })
  if ((await child.exited) !== 0) throw new Error(`failed: ${args.join(' ')}`)
}

/// After a fan-out finished: every shard of the profile must have passed
/// (`<out>/done/<shard>` holds its exit code) and shipped `<out>/<shard>.tgz`.
/// Each is unpacked into its own directory - shards write the same ledger
/// paths, so a shared directory would leave one shard's ledger standing for
/// all of them. The shards must then prove to be one run of the commit this
/// tree is at (scripts/shard-provenance.ts), and every evidence file the
/// profile requires must be there. Only after all of that are sharded
/// stages merged and files copied into this tree.
async function collect(profile: string, out: string): Promise<void> {
  const shards = SHARDS[profile]
  if (!shards) throw new Error(`no shards for profile ${profile}`)
  const problems: string[] = []
  const gate = readRun(out)
  if (!gate) throw new Error(`${out} has no run.json: nothing says which commit these shards were meant to judge`)
  const here = { profile, commit: headCommit(repository), manifestDigest: manifestDigest(repository) }
  for (const key of ['profile', 'commit', 'manifestDigest'] as const) {
    if (gate[key] !== here[key]) problems.push(`the run's ${key} is ${gate[key]}, this tree's is ${here[key]}`)
  }
  const dirty = changedPaths(repository)
  if (dirty.length) problems.push(`this tree has uncommitted changes: ${dirty.slice(0, 5).join(', ')}`)
  const unpacked = join(out, 'shards')
  rmSync(unpacked, { recursive: true, force: true })
  for (const shard of shards) {
    const code = existsSync(join(out, 'done', shard.name)) ? readFileSync(join(out, 'done', shard.name), 'utf8').trim() : 'never finished'
    if (code !== '0') problems.push(`shard ${shard.name}: ${code === 'never finished' ? code : `exit ${code}`}`)
    const tgz = join(out, `${shard.name}.tgz`)
    if (!existsSync(tgz)) { problems.push(`shard ${shard.name}: no output archive`); continue }
    const dir = join(unpacked, shard.name)
    mkdirSync(dir, { recursive: true })
    await run(['tar', 'xzf', tgz, '-C', dir])
  }
  const evidenceOf = (s: Shard) => [
    ...s.stages.flatMap((stage) => EVIDENCE[stage]?.files ?? []),
    ...(s.extra ? EXTRA_STEPS[s.extra].evidence : []),
  ]
  problems.push(...verifyShards(
    gate,
    shards.map((s) => ({ name: s.name, stages: s.stages, evidence: evidenceOf(s), mayStand: MAY_STAND })),
    (name) => join(unpacked, name),
  ))
  if (problems.length) throw new Error(`not one passing run of this commit:\n  ${problems.join('\n  ')}`)
  // The closing pass proves the banked tree; it produces nothing to bank.
  if (!PROFILES[profile]) {
    console.log(`collected ${profile}: ${shards.length} shards passed`)
    return
  }

  const copies: [string, string][] = []
  const merges: string[][] = []
  const owners = (stage: string) => shards.filter((s) => s.stages.includes(stage) || s.extra === stage)
  for (const group of bankGroups(profile)) {
    const from = owners(group.key)
    if (EVIDENCE[group.key]?.merge === 'mtr-replica') {
      const ledgers = from.map((s) => join(unpacked, s.name, 'tests/mtr/results-replica.json'))
      const absent = ledgers.filter((p) => !existsSync(p))
      if (absent.length) { problems.push(`${group.key}: shard ledgers missing: ${absent.join(', ')}`); continue }
      merges.push(ledgers)
      continue
    }
    if (from.length !== 1) { problems.push(`${group.key}: expected one shard to own it, found ${from.length}`); continue }
    for (const file of group.files) {
      const source = join(unpacked, from[0].name, file)
      if (!existsSync(source) && MAY_STAND.includes(file)) continue
      if (!existsSync(source)) { problems.push(`${group.key}: ${file} not in shard ${from[0].name}'s output`); continue }
      // A results directory holds one file per run; copy what the shard
      // wrote beside what is banked, never replace the directory.
      copies.push([source, join(repository, file)])
    }
  }
  if (problems.length) throw new Error(`evidence incomplete:\n  ${problems.join('\n  ')}`)
  // The merge has checks of its own and writes only once they pass.
  for (const ledgers of merges) {
    await run(['bun', 'run', 'run.ts'], { MTR_MODE: 'replica', MTR_MERGE: ledgers.join(',') }, join(repository, 'tests/mtr'))
  }
  for (const [source, target] of copies) cpSync(source, target, { recursive: true, force: true })
  console.log(`collected ${profile}: ${shards.length} shards passed; evidence copied for ${bankGroups(profile).map((g) => g.key).join(', ')}`)
}

function stageNames(): string[] {
  // validate.ts owns the stage definitions; read their names without
  // importing it (importing would start a run).
  const source = readFileSync(join(repository, 'scripts/validate.ts'), 'utf8')
  const block = source.slice(source.indexOf('const STAGES'), source.indexOf('\n]\n', source.indexOf('const STAGES')))
  return [...block.matchAll(/^ {4}name: '([a-z0-9-]+)'/gm)].map((m) => m[1])
}

if (import.meta.main) {
  const [command, profile, out, extra] = process.argv.slice(2)
  const problems = check(stageNames())
  if (problems.length) {
    console.error(`release manifest is inconsistent:\n  ${problems.join('\n  ')}`)
    process.exit(1)
  }
  const need = (p: string | undefined, table: Record<string, unknown>) => {
    if (!p || !table[p]) {
      console.error(`unknown profile ${p}; known: ${Object.keys(table).join(', ')}`)
      process.exit(2)
    }
    return p
  }
  const attempt = (action: () => string) => {
    try {
      console.log(action())
    } catch (error) {
      console.error(error instanceof Error ? error.message : String(error))
      process.exit(1)
    }
  }
  switch (command) {
    // These take any fan-out profile, the ones without a release policy too.
    case 'open-run':
      if (!profile || !out) { console.error('open-run <profile> <out> [--rejoin]'); process.exit(2) }
      attempt(() => openRun(repository, profile, resolve(out), extra === '--rejoin').runId)
      break
    case 'begin-shard': {
      // begin-shard <run-id> <profile> <shard>
      if (!profile || !out || !extra) { console.error('begin-shard <run-id> <profile> <shard>'); process.exit(2) }
      attempt(() => { const b = beginShard(repository, profile, out, extra); return `shard ${b.shard} of run ${b.runId} at ${b.commit}, tree ${b.cleanTree ? 'clean' : 'DIRTY'}` })
      break
    }
    case 'seal-shard':
      if (!/^\d+$/.test(profile ?? '')) { console.error('seal-shard <exit-code>'); process.exit(2) }
      attempt(() => { const r = sealShard(repository, Number(profile)); return `sealed ${Object.keys(r.files).length} files, stages ${JSON.stringify(r.stages)}` })
      break
    case 'check':
      console.log('release manifest consistent')
      break
    case 'shards':
      for (const shard of SHARDS[need(profile, SHARDS)]) console.log(`${shard.name}:${shardSpec(shard)}`)
      break
    case 'bank-groups':
      for (const group of bankGroups(need(profile, PROFILES))) console.log(`${group.subject}\t${group.files.join(' ')}`)
      break
    case 'collect':
      if (!out) { console.error('collect <profile> <fanout-out-dir>'); process.exit(2) }
      try {
        await collect(need(profile, SHARDS), resolve(out))
      } catch (error) {
        console.error(error instanceof Error ? error.message : String(error))
        process.exit(1)
      }
      break
    case 'describe': {
      const p = need(profile, PROFILES)
      console.log(`# ${p}: ${PROFILES[p].claim}\n\nStages: ${PROFILES[p].stages.join(', ')}${PROFILE_EXTRAS[p] ? ` (+ ${PROFILE_EXTRAS[p].join(', ')})` : ''}\n`)
      if (SHARDS[p]) console.log(`Shards (${SHARDS[p].length} boxes):\n${SHARDS[p].map((s) => `- ${s.name}: ${shardSpec(s)}`).join('\n')}\n`)
      console.log(`Evidence to bank:\n${bankGroups(p).map((g) => `- ${g.subject}: ${g.files.join(', ')}`).join('\n')}`)
      break
    }
    default:
      console.error('usage: release-manifest.ts check | open-run <profile> <out> [--rejoin] | begin-shard <run-id> <profile> <shard> | seal-shard <exit-code> | shards <profile> | bank-groups <profile> | collect <profile> <out> | describe <profile>')
      process.exit(2)
  }
}
