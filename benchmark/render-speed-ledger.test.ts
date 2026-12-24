import { expect, test } from 'bun:test'
import { benchColumn, caseTable, constant, corpusRun, filledProse, pairCases, parseCsv, proseFigure, round, staleProse, withConstant } from './render-speed-ledger.ts'

const HEADER =
  'measured_at,commit,scale,id,family,pintail_ms,mysql_ms,clickhouse_ms,pintail_status,mysql_status,clickhouse_status,rows,pintail_parity,clickhouse_parity,sql'
const run = (...cases: string[]) => parseCsv(`${[HEADER, ...cases.map((line) => `t,c,10000,${line}`)].join('\n')}\n`)

test('rounds the decimal value, ties to even', () => {
  expect(round(10.25, 1)).toBe(10.2)
  expect(round(187.45, 1)).toBe(187.4)
  expect(round(10.35, 1)).toBe(10.3)
  expect(round(0.75, 1)).toBe(0.8)
})

test('reads quoted statements', () => {
  const [row] = run('a,f,1,2,3,ok,ok,ok,1,equal,equal,"SELECT ""x"", 1\nFROM t"')
  expect(row.sql).toBe('SELECT "x", 1\nFROM t')
})

test('a column takes its cells from the artifact and its engine figure from the raw samples', () => {
  const samples = (...samplesMs: number[]) => ({ timings: { pintail: { samplesMs } } })
  const artifact = {
    generatedAt: '2026-01-02T00:00:00Z',
    scale: 1,
    queries: [{ name: 'Q1: counted', mysqlMs: 300, pintailMs: 4, clickhouseMs: 7 }],
    engineQueries: [{ name: 'Q1: counted', ...samples(9, 5.25, 1) }],
  }
  expect(benchColumn(artifact, ['Q1: old name'])).toEqual({ cells: [{ p: 4, m: 300, c: 7, x: 75 }], engine: [5.2] })
  expect(() => benchColumn({ ...artifact, scale: 0.1 }, ['Q1'])).toThrow('scale 0.1')
})

test('a corpus run counts only the cases both engines answered', () => {
  const rows = run(
    'a,f,1500,1000,3000,ok,ok,ok,1,equal,differs,SELECT 1',
    'b,g,500,1000,,ok,ok,error,1,not-comparable,n/a,SELECT 2',
    'c,g,,1000,10,timeout,ok,ok,1,n/a,n/a,SELECT 3',
  )
  const measured = corpusRun(rows, 'abc', '2026-12-22', 's')
  expect(measured).toMatchObject({ cases: 2, slower: 1, pintail_s: 2, mysql_s: 2, excess_s: 0.5, ahead_s: 0.5, ratio: 1 })
  expect(measured.three).toMatchObject({ cases: 1, vs_ch: 0.5 })
  expect(measured.families).toEqual({ f: 1500, g: 500 })
  expect(caseTable(rows)[2]).toMatchObject({ i: 'c', p: null, ps: 'timeout' })
  expect(proseFigure('latest.timeouts', [measured], () => rows)).toBe('1')
  expect(() => proseFigure('latest.nothing', [measured], () => rows)).toThrow('no figure')
})

test('a run is quoted with and without its LATERAL statements, and two runs over the cases they share', () => {
  const before = run('a,f,2000,1000,1,ok,ok,ok,1,equal,equal,SELECT 1')
  const after = run(
    'a,f,3000,2000,1,ok,ok,ok,1,equal,equal,SELECT 1',
    'b,f,8000,500,1,ok,ok,ok,1,equal,equal,"SELECT 2 FROM t, LATERAL (SELECT 3) d"',
    'c,f,9000,,1,ok,timeout,ok,1,n/a,n/a,"SELECT 2 FROM t, lateral (SELECT 4) d"',
  )
  const runs = [corpusRun(before, 'old', '2026-12-22', 's'), corpusRun(after, 'new', '2026-12-24', 's')]
  const quoted = (key: string) => proseFigure(key, runs, (commit) => (commit === 'old' ? before : after))
  expect(['lateral', 'lateralBoth', 'lateralPintail', 'lateralMysql', 'otherRatio'].map((name) => quoted(`latest.${name}`))).toEqual(
    ['2', '1', '8.0', '0.5', '1.500'])
  expect([quoted('old..latest.ratioFrom'), quoted('old..latest.ratioTo')]).toEqual(['2.00', '1.50'])
  expect([quoted('old..latest.threeShared'), quoted('old..latest.threeTo')]).toEqual(['1', '3000.00'])
})

test('a statement listed twice pairs with its own occurrence', () => {
  const before = run('a,f,1,1,1,ok,ok,ok,1,equal,equal,S', 'a,g,2,1,1,ok,ok,ok,1,equal,equal,S')
  const after = run('a,f,3,1,1,ok,ok,ok,1,equal,equal,S', 'a,g,4,1,1,ok,ok,ok,1,equal,equal,S', 'b,g,5,1,1,ok,ok,ok,1,equal,equal,S')
  expect(pairCases(before, after).map(([x, y]) => [x.pintail_ms, y.pintail_ms])).toEqual([['1', '3'], ['2', '4']])
})

test('a stale, unknown or untagged figure in the prose is a problem', () => {
  const page = (text: string) => `<body><p>${text}</p><script>`
  const figure = (key: string) => {
    if (key !== 'latest.cases') throw new Error(`no ${key}`)
    return '2,749'
  }
  expect(staleProse(page('In the latest run <span data-n="latest.cases">2,749</span> at scale 10,000.'), figure)).toEqual([])
  expect(staleProse(page('<span data-n="latest.cases">2,586</span>'), figure)).toHaveLength(1)
  expect(staleProse(page('<span data-n="latest.case">2,749</span>'), figure)).toEqual(['no latest.case'])
  expect(staleProse(page('The latest run has 2,749 cases'), figure)).toHaveLength(1)
})

test('a statement holding a line separator stays on its data line', () => {
  const page = withConstant('<script>\nconst CASES=[];\nconst A=1;\n', 'CASES', ['a\u2028b'])
  expect(JSON.parse(constant(page, 'CASES'))).toEqual(['a\u2028b'])
  expect(constant(page, 'A')).toBe('1')
  expect(() => constant(page, 'B')).toThrow('no B')
})

test('filling the prose writes the tagged figures and lists what changed', () => {
  const page = '<p><span data-n="a">1</span> of <span data-n="b">3</span></p><script>const X=1;'
  const filled = filledProse(page, (key) => (key === 'a' ? '2' : '3'))
  expect(filled.html).toBe(page.replace('>1<', '>2<'))
  expect(filled.changes).toEqual(['a: 1 is now 2'])
})
