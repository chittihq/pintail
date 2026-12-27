#!/usr/bin/env bun
/// Rebuilds the data in `benchmark/speed-ledger.html` from the artifacts git
/// holds, and adds a release's column to it.
///
/// Every figure on the page is read from a commit: the analytical columns
/// from `benchmark/results.json`, the corpus runs and the case table from
/// `benchmark/corpus/results.csv`. Nothing is typed in by hand, and an
/// artifact that is not committed is refused.
///
///   bun run benchmark/render-speed-ledger.ts --check
///   bun run benchmark/render-speed-ledger.ts --release v0.1.8 [--dry-run]
///     [--bench-commit <c>] [--corpus-commit <c>] [--replace]
///     [--only analytical|corpus]
///   bun run benchmark/render-speed-ledger.ts --fill
///
/// `--release` takes the newest commits that changed the two artifacts,
/// unless told otherwise, and appends one analytical column and one corpus
/// run. Earlier columns keep their bytes. `--replace` overwrites the last
/// column instead, when it already carries that release's name.
///
/// `--only` adds one of the two, for a release that has no complete run of
/// the other yet. The half not named is left as it is, with `--replace` too.
///
/// The prose is written by hand. A figure in it that comes from the data
/// sits in `<span data-n="key">`, and both modes fail when it disagrees with
/// the data, when a key means nothing, or when a paragraph about the latest
/// run holds a count without one. `--release` writes the page first and then
/// reports the stale figures with their new values, so the prose can be
/// brought up to date and checked again. `--fill` writes those values into
/// their spans and lists each one: read the sentences around them after it,
/// since a word such as "half" does not change with the number.

import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const repository = join(import.meta.dir, '..')
const pagePath = join(repository, 'benchmark', 'speed-ledger.html')
const RESULTS = 'benchmark/results.json'
const CORPUS_CSV = 'benchmark/corpus/results.csv'

/// Release candidates whose raw `results.json` was never committed. Their
/// figures exist only in the page, so they are held to this commit's copy of
/// it rather than rebuilt.
const PAGE_ONLY = new Set(['v0.1.7-rc1', 'v0.1.7-rc2', 'v0.1.7-rc3', 'v0.1.8-rc2'])
const PAGE_COMMIT = 'c0822da2'
/// Columns labelled with a commit other than the one holding their artifact.
const ARTIFACT_COMMIT: Record<string, string> = {
  'v0.1.5-rc6': '5181b82b',
  '65cde3eb': 'ed70cf8e',
  dc5a0c2d: 'c0822da2',
  '13d86eb3': '2fbbc102',
}
/// A banked artifact whose engine track the page has always left out.
const NO_ENGINE_TRACK = new Set(['v0.1.5-rc6'])
/// What a corpus run's `families` counted changed twice: the time above
/// MySQL up to the first date, Pintail's time over the cases MySQL answered
/// too up to the second, and Pintail's time over every case it answered
/// since. The families table reads the first run from `FIRST_FAMILIES`,
/// which counts it the way the latest run is counted.
const FAMILIES_BY_EXCESS_UNTIL = '2026-09-12'
const FAMILIES_BY_SHARED_UNTIL = '2026-09-13'

export type BenchCell = { p: number; m: number; c: number; x: number }
export type Bench = {
  cols: { release: string; date: string; commit: string }[]
  rows: { name: string; cells: (BenchCell | null)[] }[]
}
export type Engine = (number[] | null)[]
type Artifact = {
  generatedAt: string
  scale: number
  queries: { name: string; mysqlMs: number; pintailMs: number; clickhouseMs: number }[]
  engineQueries?: { name: string; timings: { pintail: { samplesMs: number[] } } }[]
}
export type CsvRow = Record<string, string>
export type CorpusRun = {
  commit: string
  date: string
  subject: string
  cases: number
  slower: number
  pintail_s: number
  mysql_s: number
  excess_s: number
  ahead_s: number
  ratio: number
  three: Record<'cases' | 'pintail_s' | 'mysql_s' | 'clickhouse_s' | 'vs_ch' | 'ch_vs_my', number>
  ch: Record<'total' | 'ok' | 'error' | 'timeout' | 'differs', number>
  families: Record<string, number>
}

/// Rounds a value's exact decimal expansion, ties to even: how the existing
/// columns were rounded.
export function round(value: number, digits: number): number {
  const scaled = value * 2 ** 20
  const tie = Number.isInteger(scaled) && Math.abs((value * 10 ** digits) % 1) === 0.5
  if (!tie) return Number(value.toFixed(digits))
  const down = Math.floor(value * 10 ** digits)
  return (down % 2 === 0 ? down : down + 1) / 10 ** digits
}

const sum = (values: number[]) => values.reduce((total, value) => total + value, 0)
const queryId = (name: string) => name.split(':')[0]

export function benchColumn(artifact: Artifact, names: string[]): { cells: BenchCell[]; engine: number[] | null } {
  if (artifact.scale !== 1) throw new Error(`the analytical artifact ran at scale ${artifact.scale}, not 1`)
  const find = <T extends { name: string }>(rows: T[], name: string) => {
    const row = rows.find((candidate) => queryId(candidate.name) === queryId(name))
    if (!row) throw new Error(`the analytical artifact has no ${name}`)
    return row
  }
  const cells = names.map((name) => {
    const { mysqlMs: m, pintailMs: p, clickhouseMs: c } = find(artifact.queries, name)
    return { p, m, c, x: round(m / p, 1) }
  })
  if (!artifact.engineQueries?.length) return { cells, engine: null }
  const engine = names.map((name) => {
    const samples = [...find(artifact.engineQueries!, name).timings.pintail.samplesMs].sort((a, b) => a - b)
    return round(samples[Math.floor(samples.length / 2)], 1)
  })
  return { cells, engine }
}

export function parseCsv(text: string): CsvRow[] {
  const records: string[][] = []
  let record: string[] = []
  let field = ''
  let quoted = false
  for (let i = 0; i < text.length; i += 1) {
    const char = text[i]
    if (quoted) {
      if (char !== '"') field += char
      else if (text[i + 1] === '"') {
        field += '"'
        i += 1
      } else quoted = false
    } else if (char === '"') quoted = true
    else if (char === ',') {
      record.push(field)
      field = ''
    } else if (char === '\n') {
      record.push(field)
      records.push(record)
      record = []
      field = ''
    } else field += char
  }
  if (field || record.length) throw new Error('the corpus CSV ends inside a record')
  const [header, ...rows] = records
  return rows.map((row) => {
    if (row.length !== header.length) throw new Error(`a corpus record has ${row.length} fields, not ${header.length}`)
    return Object.fromEntries(header.map((name, index) => [name, row[index]]))
  })
}

const ms = (row: CsvRow, engine: string) => Number(row[`${engine}_ms`])
const ok = (row: CsvRow, engine: string) => row[`${engine}_status`] === 'ok'
const atScale = (rows: CsvRow[]) => rows.filter((row) => row.scale === '10000')
const bothAnswered = (rows: CsvRow[]) => rows.filter((row) => ok(row, 'pintail') && ok(row, 'mysql'))

export function familyTimes(rows: CsvRow[]): Record<string, number> {
  const totals: Record<string, number> = {}
  for (const row of rows.filter((candidate) => ok(candidate, 'pintail')))
    totals[row.family] = (totals[row.family] ?? 0) + ms(row, 'pintail')
  return totals
}

export function corpusRun(all: CsvRow[], commit: string, date: string, subject: string): CorpusRun {
  const rows = atScale(all)
  if (rows.length === 0) throw new Error(`the corpus run at ${commit} has no scale 10,000`)
  const both = bothAnswered(rows)
  const three = both.filter((row) => ok(row, 'clickhouse'))
  const total = (from: CsvRow[], engine: string) => sum(from.map((row) => ms(row, engine)))
  const above = (row: CsvRow) => Math.max(0, ms(row, 'pintail') - ms(row, 'mysql'))
  const seconds = (value: number) => round(value / 1000, 1)
  const [pintail, mysql] = [total(both, 'pintail'), total(both, 'mysql')]
  const [p3, m3, c3] = ['pintail', 'mysql', 'clickhouse'].map((engine) => total(three, engine))
  const status = (name: string) => rows.filter((row) => row.clickhouse_status === name).length
  let families: Record<string, number>
  if (date <= FAMILIES_BY_EXCESS_UNTIL) {
    families = {}
    for (const row of both) families[row.family] = (families[row.family] ?? 0) + above(row)
  } else families = familyTimes(date <= FAMILIES_BY_SHARED_UNTIL ? both : rows)
  return {
    commit,
    date,
    subject,
    cases: both.length,
    slower: both.filter((row) => ms(row, 'pintail') > ms(row, 'mysql')).length,
    pintail_s: seconds(pintail),
    mysql_s: seconds(mysql),
    excess_s: seconds(sum(both.map(above))),
    ahead_s: seconds(sum(both.map((row) => Math.max(0, ms(row, 'mysql') - ms(row, 'pintail'))))),
    ratio: round(pintail / mysql, 3),
    three: {
      cases: three.length,
      pintail_s: seconds(p3),
      mysql_s: seconds(m3),
      clickhouse_s: seconds(c3),
      vs_ch: round(p3 / c3, 3),
      ch_vs_my: round(c3 / m3, 3),
    },
    ch: {
      total: rows.length,
      ok: status('ok'),
      error: status('error'),
      timeout: status('timeout'),
      differs: rows.filter((row) => row.clickhouse_parity === 'differs').length,
    },
    families: Object.fromEntries(
      Object.entries(families)
        .sort((a, b) => b[1] - a[1])
        .slice(0, 12),
    ),
  }
}

export function caseTable(all: CsvRow[]) {
  const tenth = (value: string) => (value === '' ? null : Math.round(Number(value) * 10) / 10)
  return atScale(all).map((row) => ({
    i: row.id.slice(0, 8),
    f: row.family,
    q: row.sql,
    p: tenth(row.pintail_ms),
    m: tenth(row.mysql_ms),
    c: tenth(row.clickhouse_ms),
    ps: row.pintail_status,
    ms: row.mysql_status,
    cs: row.clickhouse_status,
    pp: row.pintail_parity,
    cp: row.clickhouse_parity,
    r: row.rows,
  }))
}

/// The cases two runs have in common. Some statements appear in the corpus
/// more than once, under one id, so a case is its id and its occurrence.
export function pairCases(before: CsvRow[], after: CsvRow[]): [CsvRow, CsvRow][] {
  const known = new Map<string, CsvRow[]>()
  for (const row of before) known.set(row.id, [...(known.get(row.id) ?? []), row])
  return after.flatMap((row) => {
    const match = known.get(row.id)?.shift()
    return match ? [[match, row] as [CsvRow, CsvRow]] : []
  })
}

/// What the prose may quote. `latest.*` describes the last corpus run;
/// `<from>..<to>.*` compares two runs over the cases both answered, each
/// named by its corpus commit or `latest`.
export function proseFigure(key: string, corpus: CorpusRun[], rowsOf: (commit: string) => CsvRow[]): string {
  const count = (value: number) => value.toLocaleString('en-US')
  const last = corpus[corpus.length - 1]
  const [subject, metric] = [key.slice(0, key.lastIndexOf('.')), key.slice(key.lastIndexOf('.') + 1)]
  const rows = (commit: string) => atScale(rowsOf(commit === 'latest' ? last.commit : commit))
  const pair = /^(\w+)\.\.(\w+)$/.exec(subject)
  if (pair) {
    const [before, after] = [rows(pair[1]), rows(pair[2])]
    const shared = pairCases(before, after).filter((entry) => bothAnswered(entry).length === 2)
    const seconds = (side: 0 | 1, engine: string) => round(sum(shared.map((entry) => ms(entry[side], engine))) / 1000, 1)
    const all = shared.filter((entry) => entry.every((row) => ok(row, 'clickhouse')))
    const ofClickhouse = (side: 0 | 1) =>
      (sum(all.map((entry) => ms(entry[side], 'pintail'))) / sum(all.map((entry) => ms(entry[side], 'clickhouse')))).toFixed(2)
    const figures: Record<string, () => string> = {
      threeShared: () => count(all.length),
      threeFrom: () => ofClickhouse(0),
      threeTo: () => ofClickhouse(1),
      added: () => count(after.length - before.length),
      shared: () => count(shared.length),
      pintailFrom: () => seconds(0, 'pintail').toFixed(1),
      pintailTo: () => seconds(1, 'pintail').toFixed(1),
      mysqlFrom: () => seconds(0, 'mysql').toFixed(1),
      mysqlTo: () => seconds(1, 'mysql').toFixed(1),
      ratioFrom: () => (seconds(0, 'pintail') / seconds(0, 'mysql')).toFixed(2),
      ratioTo: () => (seconds(1, 'pintail') / seconds(1, 'mysql')).toFixed(2),
    }
    if (figures[metric]) return figures[metric]()
  } else {
    const run = subject === 'latest' ? last : corpus.find((candidate) => candidate.commit === subject)
    const of = () => rows(run!.commit)
    const status = (name: string) => count(of().filter((row) => row.pintail_status === name).length)
    const parity = (name: string) => count(of().filter((row) => row.pintail_parity === name).length)
    // A LATERAL table runs once per distinct outer row, so a few statements
    // can hold most of a run's time: the prose quotes a run with and without.
    const lateral = (row: CsvRow) => /\bLATERAL\b/i.test(row.sql)
    const time = (engine: string, only: (row: CsvRow) => boolean) =>
      sum(bothAnswered(of()).filter(only).map((row) => ms(row, engine))) / 1000
    const others = (row: CsvRow) => !lateral(row)
    const figures: Record<string, () => string> = {
      cases: () => count(run!.ch.total),
      both: () => count(run!.cases),
      three: () => count(run!.three.cases),
      chErrors: () => count(run!.ch.error),
      chTimeouts: () => count(run!.ch.timeout),
      chAnswered: () => count(run!.ch.ok),
      chDiffers: () => count(run!.ch.differs),
      chCorrect: () => count(of().filter((row) => row.clickhouse_parity === 'equal').length),
      answered: () => status('ok'),
      timeouts: () => status('timeout'),
      errors: () => status('error'),
      differs: () => parity('differs'),
      notCompared: () => parity('not-comparable'),
      ratio: () => run!.ratio.toFixed(3),
      pintail: () => run!.pintail_s.toFixed(1),
      lateral: () => count(of().filter(lateral).length),
      lateralBoth: () => count(bothAnswered(of()).filter(lateral).length),
      lateralPintail: () => time('pintail', lateral).toFixed(1),
      lateralMysql: () => time('mysql', lateral).toFixed(1),
      otherRatio: () => (time('pintail', others) / time('mysql', others)).toFixed(3),
      threePintail: () => run!.three.pintail_s.toFixed(1),
      threeClickhouse: () => run!.three.clickhouse_s.toFixed(1),
    }
    if (run && figures[metric]) return figures[metric]()
  }
  throw new Error(`the prose quotes '${key}', which is no figure of the data`)
}

const SPANS = /<span data-n="([^"]+)">([^<]*)<\/span>/g

/// The page with each tagged figure as the data has it, and what changed.
export function filledProse(html: string, figure: (key: string) => string): { html: string; changes: string[] } {
  const changes: string[] = []
  const end = html.indexOf('<script>')
  const prose = html.slice(0, end).replaceAll(SPANS, (_, key: string, shown: string) => {
    const actual = figure(key)
    if (actual !== shown) changes.push(`${key}: ${shown} is now ${actual}`)
    return `<span data-n="${key}">${actual}</span>`
  })
  return { html: prose + html.slice(end), changes }
}

/// Every figure of the prose that the data does not bear out.
export function staleProse(html: string, figure: (key: string) => string): string[] {
  const problems: string[] = []
  const prose = html.slice(html.indexOf('<body>'), html.indexOf('<script>'))
  for (const [, key, shown] of prose.matchAll(SPANS)) {
    try {
      const actual = figure(key)
      if (actual !== shown) problems.push(`${key} reads ${shown}, the data says ${actual}`)
    } catch (error) {
      problems.push(String(error instanceof Error ? error.message : error))
    }
  }
  for (const [paragraph] of prose.matchAll(/<p\b[\s\S]*?<\/p>/g)) {
    if (!/latest run/i.test(paragraph)) continue
    const bare = paragraph
      .replaceAll(SPANS, '')
      .replaceAll(/<code>.*?<\/code>|<[^>]+>|\d{4}-\d{2}-\d{2}|20,000,000 orders|scale 10,000/g, ' ')
    for (const [number] of bare.matchAll(/\d{1,3}(?:,\d{3})+|\b\d{2,}\b/g))
      problems.push(`${number} stands in a paragraph about the latest run without a data-n key`)
  }
  return problems
}

/// The page's data line `const <name>=<json>;`. Statements in the case table
/// hold U+2028, which a regular expression takes for the end of a line.
function dataLine(html: string, name: string): { start: number; end: number } {
  const at = html.indexOf(`\nconst ${name}=`)
  const end = html.indexOf('\n', at + 1)
  if (at < 0 || html[end - 1] !== ';') throw new Error(`the page has no ${name}`)
  return { start: at + `\nconst ${name}=`.length, end: end - 1 }
}
export function constant(html: string, name: string): string {
  const { start, end } = dataLine(html, name)
  return html.slice(start, end)
}
export function withConstant(html: string, name: string, value: unknown): string {
  const { start, end } = dataLine(html, name)
  return html.slice(0, start) + JSON.stringify(value) + html.slice(end)
}

function git(...args: string[]): string {
  const run = Bun.spawnSync(['git', '-C', repository, ...args], { maxBuffer: 1 << 28 })
  if (run.exitCode !== 0) throw new Error(`git ${args.join(' ')}: ${run.stderr.toString().trim()}`)
  return run.stdout.toString()
}

function main() {
  const args = process.argv.slice(2)
  const option = (name: string) => (args.includes(name) ? args[args.indexOf(name) + 1] : undefined)
  const release = option('--release')
  const fill = args.includes('--fill')
  if ([release !== undefined, fill, args.includes('--check')].filter(Boolean).length !== 1)
    throw new Error('give one of --check, --fill and --release <name>')

  let html = readFileSync(pagePath, 'utf8')
  const bench = JSON.parse(constant(html, 'BENCH')) as Bench
  const engine = JSON.parse(constant(html, 'ENGINE')) as Engine
  const corpus = JSON.parse(constant(html, 'CORPUS')) as CorpusRun[]
  const names = bench.rows.map((row) => row.name)
  const csvs = new Map<string, CsvRow[]>()
  const rowsOf = (label: string) => {
    if (!csvs.has(label)) csvs.set(label, parseCsv(git('show', `${ARTIFACT_COMMIT[label] ?? label}:${CORPUS_CSV}`)))
    return csvs.get(label)!
  }
  const artifactOf = (commit: string) => JSON.parse(git('show', `${commit}:${RESULTS}`)) as Artifact

  if (release) {
    const banked = (path: string, name: string) => {
      const given = option(name)
      if (given) return git('rev-parse', '--short=8', given).trim()
      if (git('status', '--porcelain', '--', path)) throw new Error(`${path} is not committed: bank it first`)
      return git('log', '-1', '--abbrev=8', '--format=%h', '--', path).trim()
    }
    const only = option('--only')
    if (args.includes('--only') && only !== 'analytical' && only !== 'corpus')
      throw new Error('--only takes analytical or corpus')
    const replace = args.includes('--replace')
    const last = bench.cols.at(-1)!.release === release
    if (only === 'corpus' && !last) throw new Error(`the page does not end with ${release}: add its analytical column first`)
    if (only !== 'corpus' && last && !replace) throw new Error(`the page already ends with ${release}: pass --replace`)
    // A run no newer than the column before this one is an earlier release's.
    if (only !== 'analytical' && last && replace && corpus.at(-1)!.date <= bench.cols.at(-2)!.date)
      throw new Error(`the page has no corpus run of ${release} to replace: use --only`)

    if (only !== 'corpus') {
      const benchCommit = banked(RESULTS, '--bench-commit')
      if (last) {
        bench.cols.pop()
        engine.pop()
        for (const row of bench.rows) row.cells.pop()
      }
      const artifact = artifactOf(benchCommit)
      const same = bench.cols.find(
        (column) => !PAGE_ONLY.has(column.release) &&
          artifactOf(ARTIFACT_COMMIT[column.release] ?? column.commit).generatedAt === artifact.generatedAt,
      )
      if (same) throw new Error(`${RESULTS} at ${benchCommit} is the run ${same.release} already shows`)
      const column = benchColumn(artifact, names)
      bench.cols.push({ release, date: artifact.generatedAt.slice(0, 10), commit: benchCommit })
      bench.rows.forEach((row, index) => row.cells.push(column.cells[index]))
      engine.push(column.engine)
      html = withConstant(html, 'BENCH', bench)
      html = withConstant(html, 'ENGINE', engine)
      console.log(`${release}: analytical run ${benchCommit}`)
    }
    if (only !== 'analytical') {
      const corpusCommit = banked(CORPUS_CSV, '--corpus-commit')
      if (last && replace) corpus.pop()
      const csv = parseCsv(git('show', `${corpusCommit}:${CORPUS_CSV}`))
      const measured = csv[0].measured_at
      const shown = corpus.find((run) => rowsOf(run.commit)[0].measured_at === measured)
      if (shown) throw new Error(`${CORPUS_CSV} at ${corpusCommit} is the run ${shown.commit} already shows`)
      const subject = git('log', '-1', '--format=%s', corpusCommit).trim()
      corpus.push(corpusRun(csv, corpusCommit, measured.slice(0, 10), subject))
      csvs.set(corpusCommit, csv)
      html = withConstant(html, 'CORPUS', corpus)
      html = withConstant(html, 'FIRST_FAMILIES', familyTimes(atScale(rowsOf(corpus[0].commit))))
      html = withConstant(html, 'CASES', caseTable(csv))
      console.log(`${release}: corpus run ${corpusCommit} (measured at ${csv[0].commit})`)
    }
    if (!args.includes('--dry-run')) writeFileSync(pagePath, html)
  }

  if (fill) {
    const filled = filledProse(html, (key) => proseFigure(key, corpus, rowsOf))
    html = filled.html
    writeFileSync(pagePath, html)
    for (const change of filled.changes) console.log(change)
  }

  const problems: string[] = []
  const same = (what: string, actual: unknown, expected: unknown) => {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) problems.push(`${what} is not what its artifact says`)
  }
  const page = git('show', `${PAGE_COMMIT}:benchmark/speed-ledger.html`)
  const pageBench = JSON.parse(constant(page, 'BENCH')) as Bench
  const pageEngine = JSON.parse(constant(page, 'ENGINE')) as Engine
  let rebuilt = 0
  bench.cols.forEach((column, index) => {
    const cells = bench.rows.map((row) => row.cells[index])
    if (PAGE_ONLY.has(column.release)) {
      const at = pageBench.cols.findIndex((candidate) => candidate.release === column.release)
      same(`${column.release}`, [column, cells, engine[index]], [
        pageBench.cols[at], pageBench.rows.map((row) => row.cells[at]), pageEngine[at],
      ])
      return
    }
    const built = benchColumn(artifactOf(ARTIFACT_COMMIT[column.release] ?? column.commit), names)
    same(`${column.release}`, cells, built.cells)
    same(`${column.release}'s engine track`, engine[index], NO_ENGINE_TRACK.has(column.release) ? null : built.engine)
    rebuilt += 1
  })
  for (const run of corpus) same(`corpus run ${run.commit}`, run, corpusRun(rowsOf(run.commit), run.commit, run.date, run.subject))
  const last = corpus.at(-1)!
  same('the case table', JSON.parse(constant(html, 'CASES')), caseTable(rowsOf(last.commit)))
  same('the first run\'s families', JSON.parse(constant(html, 'FIRST_FAMILIES')), familyTimes(atScale(rowsOf(corpus[0].commit))))
  for (const problem of staleProse(html, (key) => proseFigure(key, corpus, rowsOf))) problems.push(`prose: ${problem}`)

  if (problems.length > 0) {
    for (const problem of problems) console.error(problem)
    process.exit(1)
  }
  console.log(
    `speed ledger: ${rebuilt} of ${bench.cols.length} analytical columns rebuilt from their artifacts ` +
      `(${bench.cols.length - rebuilt} held to ${PAGE_COMMIT}'s page), ${corpus.length} corpus runs, ` +
      `${last.ch.total} cases, prose figures agree`,
  )
}

if (import.meta.main) {
  try {
    main()
  } catch (error) {
    console.error(error instanceof Error ? error.message : error)
    process.exit(1)
  }
}
