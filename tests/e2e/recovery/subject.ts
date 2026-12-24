import { Database } from 'bun:sqlite'
import { join } from 'node:path'
import { writeFileSync } from 'node:fs'
import mysql from 'mysql2/promise'
import { dsnHost } from '../lib'
import { operatorApi, type Context, type Mode, type Source } from './harness'
import { FaultProxy } from './fault-proxy'

export type Key = 'int' | 'comp' | 'text' | 'nokey'
/** What the source does to the subject table beside inserting into every table. */
export type Writes = 'ins' | 'upd' | 'del' | 'addcol' | 'dropcol' | 'droptab'
/** Two pages of a copy: the first ends at 100,000 rows. */
export const SEEDED = 150_000
export const PAGE = 100_000
/** How long a mirror may take to be right; a run on a build that is broken on purpose shortens it. */
const SETTLE = Number(process.env.PINTAIL_RECOVERY_SETTLE_MS) || 90_000
const LIVE = ['streaming', 'polling']

interface TableStatus { name: string; state: string; last_error?: string; resync_advised?: { reason: string; columns: { name: string; defect: string }[] } }
export interface Status {
  state: string
  tables: TableStatus[]
  effective_mode?: string | null
  replication: { any_host?: string; caught_up: boolean; watermark: string; last_cycle_seconds?: number; waiting_for_source?: { since: string; missing_transactions: number; server: string; read_from?: string; needs_confirmation: boolean; confirm?: string; aside: boolean; same_data?: string; message: string } }
}
export interface Run { id: string; kind: string; status: string; error?: string; rows: number }
/** One table that does not hold what the source holds, and how the product describes it. */
export interface Wrong { table: string; expected: string; found: string; how: string; reads: string }

const quote = (name: string) => `\`${name}\``
/** Rows and a sum over a checksum of every column: a row held twice changes both. */
const digest = (table: string, columns: string[]) =>
  `SELECT COUNT(*), COALESCE(SUM(CRC32(CONCAT_WS('|',${columns.map(c => `COALESCE(${quote(c)},'~')`).join(',')}))),0) FROM ${quote(table)}`

const keyColumns: Record<Key, [definition: string, expression: string, constraint: string]> = {
  int: ['', '', ', PRIMARY KEY(id)'],
  // Neither of these copies in the order of `id`, so every page mixes old and new rows.
  comp: ['grp INT NOT NULL,', 'MOD(ABS(id),7),', ', PRIMARY KEY(grp,id)'],
  // Upper and lower case: the source's collation and a byte order disagree.
  text: ['code VARCHAR(32) NOT NULL,', "CONCAT(IF(MOD(id,2)=0,'k','K'),LPAD(id+1000000,8,'0')),", ', PRIMARY KEY(code)'],
  nokey: ['', '', ''],
}
/** A seeded row no writer touches: one in each thousand. */
const ANCHOR = `id BETWEEN 1 AND ${SEEDED} AND MOD(id,1000)=7`
const ANCHORS = SEEDED / 1000

/**
 * A second database of the scenario's process, with one large table under
 * test (`m_subject`) between small ones that are copied before it (`a_side`,
 * `b_doomed`) and after it (`z_tail`). Its connections go through a proxy.
 */
export class Subject {
  readonly schema = `sub_${crypto.randomUUID().slice(0, 8)}`
  readonly proxy: FaultProxy
  id = ''
  private key = ''
  private root!: mysql.Connection
  private writer?: mysql.Connection
  /** One connection for the scenario and one for the watcher: a failed read drops its own only. */
  private readonly replicas: { scenario?: mysql.Connection; watcher?: mysql.Connection } = {}
  private writing = false
  private task?: Promise<void>
  private watching = false
  private watcher?: Promise<void>
  private quietAt = Infinity
  written = 0
  reconcileSeconds = 5
  /** Tables the database is told to leave out. */
  leftOut: string[] = []
  /** Samples in which a table read as healthy and could not have been right. */
  readonly violations: string[] = []
  readonly seen: string[] = []
  samples = 0
  /** What happened on the way, told with the verdict. */
  readonly notes: string[] = []
  /** What polling does by itself, copy or no copy, and is reported beside the verdict. */
  readonly known = new Set<string>()

  constructor(readonly ctx: Context, readonly keys: Key, readonly mode: Mode, readonly source: Source = ctx.source) {
    this.proxy = new FaultProxy(source.host, source.port)
  }
  get path() { return `/api/databases/${this.id}` }
  api<T>(path: string, method = 'GET', body?: unknown) { return operatorApi<T>(this.ctx, path, { method, body }) }
  async sql(statement: string) { await this.root.query({ sql: statement, timeout: 60_000 }) }
  async rows(statement: string): Promise<string[][]> {
    const [rows] = await this.root.query({ sql: statement, rowsAsArray: true, timeout: 60_000 })
    return (rows as unknown[][]).map(row => row.map(String))
  }
  async replicaRows(statement: string, reader: 'scenario' | 'watcher' = 'scenario'): Promise<string[][]> {
    // A restart of the process closed it.
    if ((this.replicas[reader] as { connection?: { _closing?: boolean } } | undefined)?.connection?._closing) this.replicas[reader] = undefined
    const connection = this.replicas[reader] ??= await mysql.createConnection({ host: '127.0.0.1', port: this.ctx.wirePort, user: this.schema, password: this.key,
      database: this.schema, supportBigNumbers: true, bigNumberStrings: true, dateStrings: true, connectTimeout: 3_000 })
    try {
      const [rows] = await connection.query({ sql: statement, rowsAsArray: true, timeout: 30_000 })
      // A SET answers without rows.
      if (!Array.isArray(rows)) return []
      return (rows as unknown[][]).map(row => row.map(String))
    } catch (error) { connection.destroy(); this.replicas[reader] = undefined; throw error }
  }
  private dropReplicas() { for (const reader of ['scenario', 'watcher'] as const) { this.replicas[reader]?.destroy(); this.replicas[reader] = undefined } }
  createSubject(source = 'seed') {
    const [definition, expression, constraint] = keyColumns[this.keys]
    const digits = (n: number) => `d${n}(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d${n} WHERE n<9)`
    return `CREATE TABLE m_subject(${definition} id BIGINT NOT NULL, seq BIGINT NOT NULL, body VARCHAR(40), note VARCHAR(16), amount DECIMAL(12,2)${constraint});
      INSERT INTO m_subject WITH RECURSIVE ${digits(1)} SELECT ${expression} id,0,CONCAT('${source}-',id),'n',id/100 FROM (
        SELECT 1+a.n+10*b.n+100*c.n+1000*d.n+10000*e.n+100000*f.n AS id FROM d1 a,d1 b,d1 c,d1 d,d1 e,d1 f WHERE f.n<2) numbers
        WHERE id<=${SEEDED} ORDER BY id;
      ${this.keys === 'nokey' ? "INSERT INTO m_subject VALUES(0,0,'twin','n',1),(0,0,'twin','n',1),(0,0,'twin','n',1);" : ''}`
  }
  static small(name: string, rows = 100, origin = 'seed') {
    return `CREATE TABLE ${name}(id BIGINT PRIMARY KEY, seq BIGINT NOT NULL, body VARCHAR(40));
      INSERT INTO ${name} VALUES ${Array.from({ length: rows }, (_, i) => `(${i + 1},0,'${origin}-${i + 1}')`).join(',')};`
  }
  /** Creates the source schema. `early` leaves out the tables a partial copy brings in later. */
  async seed(early = false, origin = 'seed') {
    this.root = await this.source.connect()
    this.ctx.additionalSchemas.add(this.schema)
    await this.sql(`CREATE DATABASE ${this.schema}; USE ${this.schema}; ${Subject.small('a_side', 100, origin)}`)
    if (!early) await this.late(origin)
  }
  /** A schema of the scenario's own instead of the standard tables. */
  async seedWith(statements: string) {
    this.root = await this.source.connect()
    if (this.source === this.ctx.source) this.ctx.additionalSchemas.add(this.schema)
    await this.sql(`CREATE DATABASE ${this.schema}; USE ${this.schema}; ${statements}`)
  }
  async late(origin = 'seed') { await this.sql(`${Subject.small('b_doomed', 100, origin)} ${this.createSubject(origin)} ${Subject.small('z_tail', 100, origin)}`) }
  async connectDatabase(probe = true) { await this.proxy.start(); await this.register(probe) }
  /** The same source under a new database record, after the first was deleted. */
  async reconnect() { this.dropReplicas(); await this.register(true) }
  private async register(probe: boolean) {
    this.id = (await this.api<{ id: string }>('/api/databases', 'POST', { name: this.schema, dsn: this.dsn(), ...this.settings() })).id
    if (probe) await this.api(`${this.path}/probe`)
    this.key = (await this.api<{ secret: string }>(`${this.path}/api-keys`, 'POST', { name: 'subject', scopes: ['read', 'query'] })).secret
  }
  dsn(port = this.proxy.localPort) { return `mysql://pintail:pintail@127.0.0.1:${port}/${this.schema}` }
  directDsn(source: Source) { return `mysql://pintail:pintail@${dsnHost(source.host)}:${source.port}/${this.schema}` }
  settings(change: Record<string, unknown> = {}) {
    return { mode: this.mode, keyless_policy: 'auto_resync', poll_interval_seconds: 1, reconcile_interval_seconds: this.reconcileSeconds,
      ...(this.leftOut.length ? { exclude_tables: this.leftOut } : {}), ...change }
  }
  async configure(change: Record<string, unknown>) { await this.api(this.path, 'PUT', { name: this.schema, ...this.settings(change) }) }
  /** Asks again while a cycle holds the job slot; a copy the supervisor began by itself counts. */
  async ask(suffix: string, body?: unknown) {
    const deadline = Date.now() + 60_000
    while (true) {
      try { await this.api(`${this.path}${suffix}`, 'POST', body); return }
      catch (error) {
        if (!String(error).includes('HTTP 409:') || Date.now() > deadline) throw error
        await Bun.sleep(100)
      }
    }
  }
  /** The first copy, up to a mirror that is exact. */
  async land() {
    await this.connectDatabase()
    await this.ask('/snapshot', { force: false })
    const wrong = await this.settle('landed')
    if (wrong.length) throw new Error(`the first copy did not land: ${JSON.stringify(wrong)}`)
  }
  /** Compares with another server from here on. */
  async follow(source: Source) { this.root.destroy(); this.root = await source.connect(this.schema) }
  async status(): Promise<Status> {
    const status = await this.api<Omit<Status, 'replication'> & { replication?: Status['replication'] }>(`${this.path}/snapshot/status`)
    // Releases before 0.1.8 do not say how far they are: a live state is all their claim.
    return { ...status, replication: status.replication ?? { caught_up: LIVE.includes(status.state), watermark: 'not reported', last_cycle_seconds: 0 } }
  }
  activity() { return this.api<Run[]>(`/api/activity?db=${this.id}&limit=1000`) }
  /** The metadata database, read beside the running process. */
  meta<T>(read: (database: Database) => T): T {
    const database = new Database(join(this.ctx.dataDir, 'pintail-meta.db'), { readonly: true })
    try { return read(database) } finally { database.close() }
  }
  /** Where the stream stands; when that was written says nothing. */
  checkpoint() { return JSON.stringify(this.meta(db => db.query('SELECT kind,gtid_set,binlog_file,binlog_pos FROM checkpoints WHERE db_id=?').get(this.id))) }

  /** One transaction after another: a row into every table, above and below the keys already copied. */
  startWriting(kind: Writes, pace = 40) {
    const extra = (k: number) => {
      // One row of the first page and one of the second, never an anchor.
      const ids = `${(k % 90) * 1000 + 100 + Math.floor(k / 90)},${(k % 40) * 1000 + 110_100 + Math.floor(k / 40)}`
      return kind === 'upd' ? `UPDATE m_subject SET seq=${k},body='updated-${k}' WHERE id IN (${ids});`
        : kind === 'del' ? `DELETE FROM m_subject WHERE id IN (${ids});` : ''
    }
    const [definition, expression] = keyColumns[this.keys]
    const into = `${definition ? `${definition.split(' ')[0]},` : ''}id,seq,body,amount`
    this.writing = true
    this.quietAt = Infinity
    this.task = (async () => {
      this.writer = await this.source.connect(this.schema)
      while (this.writing) {
        const k = this.written + 1
        await this.writer.query({ sql: `START TRANSACTION;
          INSERT INTO a_side(id,seq,body) VALUES(${1000 + k},${k},'live');
          INSERT INTO m_subject(${into}) SELECT ${expression} id,${k},'live',1.5 FROM (SELECT ${200_000 + k} AS id UNION ALL SELECT ${-k}) added;
          ${extra(k)} INSERT INTO z_tail(id,seq,body) VALUES(${1000 + k},${k},'live'); COMMIT`, timeout: 60_000 })
        this.written = k
        if (pace) await Bun.sleep(pace)
      }
    })()
    this.task.catch(() => {})
  }
  async stopWriting() {
    this.writing = false
    await this.task
    this.task = undefined
    this.writer?.destroy(); this.writer = undefined
    this.quietAt = Date.now()
  }

  /**
   * From here on, whatever the lag: no row twice, and no row missing that the
   * source has held all along, in a table that reads as live.
   */
  watch() {
    this.watching = true
    this.watcher = (async () => {
      while (this.watching) {
        try {
          const before = await this.status()
          const reads = `${before.state}: ${before.tables.map(t => `${t.name}=${t.state}`).join(' ')}`
          if (this.seen.at(-1) !== reads) this.seen.push(reads)
          for (const table of ['a_side', 'm_subject', 'z_tail']) {
            const live = (s: Status) => LIVE.includes(s.state) && s.tables.some(t => t.name === table && LIVE.includes(t.state))
            if (!live(before)) continue
            const seeded = table === 'm_subject' ? ANCHOR : 'id BETWEEN 1 AND 100'
            const wanted = table === 'm_subject' ? ANCHORS : 100
            const [[rows, ids, old]] = await this.replicaRows(`SELECT COUNT(*),COUNT(DISTINCT id),COALESCE(SUM(${seeded}),0) FROM ${table} WHERE id<>0`, 'watcher')
            if (!live(await this.status())) continue
            this.samples++
            if (rows === '0' && this.mode === 'polling' && this.keys === 'nokey' && table === 'm_subject') {
              // Every poll that finds a keyless table changed empties it before it stores the new rows.
              this.known.add('a changed keyless table is served without any row while polling replaces it')
              continue
            }
            if (rows !== ids) this.violation(`${table} reads as live and holds ${Number(rows) - Number(ids)} rows twice`)
            if (Number(old) < wanted) this.violation(`${table} reads as live without ${wanted - Number(old)} of ${wanted} rows the source always had`)
          }
        } catch { /* The process is down, or the table has no rows to serve. */ }
        await Bun.sleep(100)
      }
    })()
  }
  async stopWatching() { this.watching = false; await this.watcher }
  private violation(text: string) { if (this.violations.length < 20) this.violations.push(text) }

  /** Whatever the status says, a table that answers must hold the rows the source always had. */
  async answers(when: string) {
    for (const table of ['a_side', 'm_subject', 'z_tail']) {
      const [seeded, wanted] = table === 'm_subject' ? [ANCHOR, ANCHORS] : ['id BETWEEN 1 AND 100', 100]
      const held = await this.replicaRows(`SELECT COALESCE(SUM(${seeded}),0) FROM ${table}`).then(rows => rows[0][0], () => 'refused')
      this.notes.push(`${when}: ${table} ${held === 'refused' ? 'is refused' : `answers with ${held}/${wanted}`}`)
      if (held !== 'refused' && Number(held) < wanted) this.violation(`${when}, ${table} answers queries without ${wanted - Number(held)} of ${wanted} rows the source always had`)
    }
  }
  private async sourceTables() { return (await this.rows(`SELECT table_name FROM information_schema.tables WHERE table_schema='${this.schema}' ORDER BY table_name`)).map(row => row[0]) }
  private async columns(table: string) {
    return (await this.rows(`SELECT column_name FROM information_schema.columns WHERE table_schema='${this.schema}' AND table_name='${table}' ORDER BY ordinal_position`)).map(row => row[0])
  }
  /** Every table the source has, compared by count and checksum; then the ones it no longer has. */
  async compare(excluded: string[] = []): Promise<{ wrong: Wrong[]; status: Status; settled: boolean }> {
    const status = await this.status()
    const cycled = Date.now() - (status.replication.last_cycle_seconds ?? Infinity) * 1000
    const claims = status.replication.caught_up && cycled > this.quietAt + 10_000
    const wrong: Wrong[] = []
    const names = (await this.sourceTables()).filter(name => !excluded.includes(name))
    const reads = (name: string) => {
      const table = status.tables.find(t => t.name === name)
      return `table ${table?.state ?? 'absent'}, database ${status.state}, caught_up=${status.replication.caught_up}`
    }
    let unsettled = !LIVE.includes(status.state) || !status.replication.caught_up
    for (const table of names) {
      const query = digest(table, await this.columns(table))
      const [expected] = await this.rows(query)
      const found = await this.replicaRows(query).then(rows => rows[0], error => ['error', String(error).slice(0, 160)])
      if (!LIVE.includes(status.tables.find(t => t.name === table)?.state ?? '')) unsettled = true
      if (expected.join() !== found.join()) wrong.push({ table, expected: expected[0], found: found[0] === 'error' ? found[1] : found[0], how: '', reads: reads(table) })
    }
    for (const table of status.tables) {
      if (!names.includes(table.name) && !excluded.includes(table.name) && LIVE.includes(table.state)) {
        if (this.mode === 'polling') { this.known.add('polling does not notice a dropped table, which stays live'); continue }
        wrong.push({ table: table.name, expected: 'no table', found: 'a live one', how: '', reads: reads(table.name) })
      }
    }
    if (claims) for (const table of wrong.filter(w => !/timeout/i.test(w.found))) this.violation(`${table.table} is wrong (${table.expected} rows, found ${table.found}) while ${table.reads}`)
    return { wrong, status, settled: !unsettled && wrong.length === 0 }
  }
  /** Says in what way a table is wrong, by the rows' identity. */
  private async explain(wrong: Wrong) {
    if (!/^\d+$/.test(wrong.found) || !/^\d+$/.test(wrong.expected)) return
    const count = (rows: string[][]) => {
      const counts = new Map<string, number>()
      for (const row of rows) { const key = row.join('|'); counts.set(key, (counts.get(key) ?? 0) + 1) }
      return counts
    }
    const query = `SELECT ${(await this.columns(wrong.table)).map(quote).join(',')} FROM ${quote(wrong.table)}`
    const source = count(await this.rows(query)), replica = count(await this.replicaRows(query))
    let twice = 0, foreign = 0, missing = 0
    for (const [row, n] of replica) { const extra = n - (source.get(row) ?? 0); if (extra > 0) { if (source.has(row)) twice += extra; else foreign += extra } }
    for (const [row, n] of source) missing += Math.max(0, n - (replica.get(row) ?? 0))
    wrong.how = `${twice} extra copies, ${foreign} rows the source does not hold, ${missing} missing`
  }
  /** Waits until every table is exact and the product says so; returns what is still wrong at the deadline. */
  async settle(label: string, timeout = SETTLE, excluded: string[] = []): Promise<Wrong[]> {
    const deadline = Date.now() + timeout
    let last: Awaited<ReturnType<Subject['compare']>> | undefined
    let failure = ''
    do {
      try { last = await this.compare(excluded); if (last.settled) return [] } catch (error) { failure = String(error) }
      await Bun.sleep(500)
    } while (Date.now() < deadline)
    const wrong = last?.wrong ?? [{ table: '*', expected: 'a comparison', found: failure, how: '', reads: 'unknown' }]
    for (const table of wrong) await this.explain(table).catch(error => { table.how = String(error).slice(0, 160) })
    if (!wrong.length) wrong.push({ table: '*', expected: 'healthy', found: 'the right rows', how: 'never reported healthy',
      reads: `database ${last!.status.state}, ${JSON.stringify(last!.status.replication)}, ${last!.status.tables.map(t => `${t.name}=${t.state}${t.last_error ? ` (${t.last_error.slice(0, 120)})` : ''}`).join(', ')}` })
    const errors = [...new Set((await this.activity().catch(() => [])).filter(r => r.status === 'error').map(r => `${r.kind}: ${r.error?.slice(0, 200)}`))]
    writeFileSync(join(this.ctx.artifactDir, `wrong-${label}.json`), JSON.stringify({ label, wrong, errors, violations: this.violations, seen: this.seen, written: this.written }, null, 2))
    return wrong
  }
  /** The verdict: exact now, exact after another restart, and never healthy while wrong. */
  async prove(timeout?: number, excluded: string[] = []) {
    if (this.writing) await this.stopWriting()
    const text = (wrong: Wrong[]) => wrong.map(w => `${w.table}: expected ${w.expected}, found ${w.found} (${w.how}); ${w.reads}`).join(' || ')
    const quiet = Date.now()
    this.quietAt = Math.min(this.quietAt, quiet)
    let wrong = await this.settle('recovered', timeout, excluded)
    if (!wrong.length) this.notes.push(`exact and healthy ${((Date.now() - quiet) / 1000).toFixed(1)}s after the last write`)
    const problems = wrong.length ? [text(wrong)] : []
    if (!wrong.length) {
      await this.ctx.restart(); this.dropReplicas()
      wrong = await this.settle('restarted', 60_000, excluded)
      if (wrong.length) problems.push(`after another restart: ${text(wrong)}`)
    }
    this.watching = false
    await this.watcher
    for (const detail of this.known) this.ctx.checks.push({ scenario: this.ctx.scenario.slug, area: this.ctx.scenario.area, check: 'polling:known-gap', status: 'WARN', detail })
    const healthy = [...new Set(this.violations)]
    this.ctx.check('copy:exact-and-never-healthy-while-wrong', !problems.length && !healthy.length,
      [...problems, ...healthy.map(v => `HEALTHY WHILE WRONG: ${v}`)].join(' || ') || [`${this.written} transactions, ${this.samples} samples`, ...this.notes].join('; '))
  }
  async close() {
    this.writing = false; this.watching = false
    await this.task?.catch(() => {}); await this.watcher
    this.writer?.destroy(); this.dropReplicas()
    if (this.id && this.ctx.alive) await this.api(this.path, 'DELETE').catch(() => {})
    await this.proxy.close()
    this.root?.destroy()
  }
}

/** Runs `body` with the scenario's own database paused, so that only the subject reaches a failpoint. */
export async function withSubject(ctx: Context, subject: Subject, body: () => Promise<void>) {
  const mode = (mode: string) => operatorApi(ctx, `${ctx.path}/mode`, { method: 'POST', body: { mode } })
  await mode('paused')
  let failed = false
  try { await body() } catch (error) { failed = true; throw error } finally {
    await subject.close()
    try { if (!ctx.alive) { await ctx.stop(); await ctx.start() }; await mode(ctx.mode) } catch (error) { if (!failed) throw error }
  }
  // Nothing of the subject may stay armed for the harness's own proof.
  await ctx.restart()
}
