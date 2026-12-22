import { createHash } from 'node:crypto'
import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import mysql from 'mysql2/promise'
import { operatorApi, until, type Context, type Scenario } from '../harness'
import { seedStandard } from '../schema'

/**
 * Source server lifecycle faults: the MySQL server itself restarts, stops or
 * dies while Pintail streams from it under a live write load. Every scenario
 * measures the same things - when replication went unhealthy, how far the
 * replica fell behind the source, whether it came back with no action, how
 * long that took - and ends on the exact comparison every recovery scenario
 * ends on, with a row count and checksum per table recorded beside it.
 */

const BEAT_MS = 100

export async function seedLifecycle(ctx: Context) {
  await seedStandard(ctx)
  await ctx.sql(`CREATE TABLE widgets(id BIGINT PRIMARY KEY, qty INT NOT NULL, label VARCHAR(32), touched_at DATETIME(6) NOT NULL);
    CREATE TABLE beats(id BIGINT PRIMARY KEY, written_ms BIGINT NOT NULL);
    SET SESSION cte_max_recursion_depth=5000;
    INSERT INTO widgets WITH RECURSIVE d(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM d WHERE n<2000)
      SELECT n, n % 97, CONCAT('w-', n), '2024-01-01' FROM d`)
}

/** A table large enough that its copy is still running when the source goes away. */
export async function seedLifecycleBig(ctx: Context) {
  await seedLifecycle(ctx)
  await ctx.sql(`CREATE TABLE big(id BIGINT PRIMARY KEY,value VARCHAR(32));
    INSERT INTO big WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d WHERE n<9)
    SELECT 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n,'original'
    FROM d a CROSS JOIN d b CROSS JOIN d c CROSS JOIN d e CROSS JOIN d f CROSS JOIN d g
    WHERE 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n <= 600000`)
}

/**
 * Writes inserts, updates and deletes to `widgets` and one heartbeat row per
 * iteration to `beats`, reconnecting through the outage. A write whose
 * outcome the outage hid is not retried: the comparison reads what the source
 * actually holds. `lastCommitted` is the newest heartbeat the source
 * acknowledged, which is what the replica's staleness is measured against.
 */
class Load {
  running = true
  connection?: mysql.Connection
  beat = 0
  nextWidget = 100_000
  lastCommitted = 0
  committed = 0
  failures = 0
  /** A sequence number for the first heartbeat the source acknowledged after `mark()`. */
  firstAfterMark?: { id: number; ms: number }
  private marked = false
  private task: Promise<void>
  constructor(private ctx: Context) { this.task = this.run() }
  mark() { this.marked = true; this.firstAfterMark = undefined }
  private async run() {
    while (this.running) {
      try {
        this.connection ??= await mysql.createConnection({ host: this.ctx.source.host, port: this.ctx.source.port, user: 'root',
          password: 'pintail-root', database: this.ctx.schema, connectTimeout: 2_000 })
        const op = this.beat % 3
        const q = (sql: string, values: unknown[] = []) => this.connection!.query({ sql, timeout: 5_000 }, values)
        if (op === 0) await q("INSERT INTO widgets(id,qty,label,touched_at) VALUES(?,?,?,NOW(6))", [this.nextWidget++, this.beat % 50, `load-${this.beat}`])
        else if (op === 1) await q('UPDATE widgets SET qty=qty+1,touched_at=NOW(6) WHERE id=?', [1 + (this.beat * 7919) % 2000])
        else await q('DELETE FROM widgets WHERE id=?', [1 + (this.beat * 104729) % 2000])
        const id = ++this.beat
        const ms = Date.now()
        await q('INSERT INTO beats VALUES(?,?)', [id, ms])
        this.lastCommitted = ms
        this.committed++
        if (this.marked && !this.firstAfterMark) this.firstAfterMark = { id, ms }
      } catch {
        this.failures++
        this.connection?.destroy(); this.connection = undefined
        this.beat++
        await Bun.sleep(200)
        continue
      }
      await Bun.sleep(BEAT_MS)
    }
  }
  async stop() { this.running = false; await this.task; this.connection?.destroy() }
}

interface Measure {
  scenario: string
  fault: string
  faultAt: number
  sourceBackAt?: number
  firstUnhealthyAt?: number
  unhealthyStates: string[]
  peakLagMs: number
  recoveredAt?: number
  errorRuns: number
  exportedErrors: string[]
  exportedWarnings: string[]
  recoveryEvents: string[]
  tables: Record<string, { rows: number; sha256: string; replicaRows: number; replicaSha256: string }>
}

/**
 * Samples replication from the outside every 250 ms: the database's state,
 * new error runs, and the replica's newest heartbeat against the source's.
 */
class Watch {
  running = true
  private task: Promise<void>
  constructor(private ctx: Context, private load: Load, readonly measure: Measure, private knownRuns: Set<string>) { this.task = this.run() }
  private async run() {
    let tick = 0
    while (this.running) {
      const now = Date.now()
      try {
        const status = await this.ctx.status()
        const unhealthy = !['streaming', 'polling'].includes(status.state) || status.tables.some(t => !['streaming', 'polling', 'completed'].includes(t.state))
        if (unhealthy) {
          this.measure.firstUnhealthyAt ??= now
          const label = `${status.state}:${status.tables.filter(t => !['streaming', 'polling', 'completed'].includes(t.state)).map(t => `${t.name}=${t.state}`).join(',')}`
          if (!this.measure.unhealthyStates.includes(label)) this.measure.unhealthyStates.push(label)
        }
      } catch { /* the API answers through the outage; a slow answer is not a state */ }
      if (tick++ % 4 === 0) {
        try {
          const runs = await this.ctx.activity()
          for (const run of runs) if (!this.knownRuns.has(run.id) && run.status === 'error') {
            this.knownRuns.add(run.id); this.measure.errorRuns++
            this.measure.firstUnhealthyAt ??= now
          }
        } catch { /* as above */ }
      }
      try {
        const [row] = await this.ctx.replicaRows('SELECT MAX(id), MAX(written_ms) FROM beats')
        const replicaMs = Number(row?.[1] ?? 0)
        const replicaId = Number(row?.[0] ?? 0)
        if (this.load.lastCommitted && replicaMs) this.measure.peakLagMs = Math.max(this.measure.peakLagMs, this.load.lastCommitted - replicaMs)
        const after = this.load.firstAfterMark
        if (after && replicaId >= after.id && this.measure.recoveredAt === undefined) this.measure.recoveredAt = now
      } catch { /* replica reads are retried on the next sample */ }
      await Bun.sleep(250)
    }
  }
  async stop() { this.running = false; await this.task }
}

async function tableDigest(ctx: Context, replica: boolean) {
  const result: Record<string, { rows: number; sha256: string }> = {}
  const tables = (await ctx.rows(`SELECT table_name FROM information_schema.tables WHERE table_schema='${ctx.schema}' AND table_type='BASE TABLE' ORDER BY table_name`)).map(r => String(r[0]))
  for (const table of tables) {
    const columns = (await ctx.rows(`SELECT column_name FROM information_schema.columns WHERE table_schema='${ctx.schema}' AND table_name='${table}' ORDER BY ordinal_position`)).map(r => `\`${r[0]}\``)
    const rows = await ctx.allRows(`SELECT ${columns.join(',')} FROM \`${table}\` ORDER BY ${columns.join(',')}`, replica)
    const hash = createHash('sha256')
    for (const row of rows) hash.update(JSON.stringify(row.map(v => v === null ? null : String(v))) + '\n')
    result[table] = { rows: rows.length, sha256: hash.digest('hex').slice(0, 16) }
  }
  return result
}

type Fault = (ctx: Context, measure: Measure, load: Load) => Promise<void>

/**
 * `promptMs`: the longest the other tables may wait, after the source is
 * back, for a write committed then - a copy the outage cut short must not
 * hold the database's stream while it waits to start over.
 */
async function lifecycle(ctx: Context, fault: string, inject: Fault, promptMs?: number) {
  // The suite's own churn holds one source connection that does not
  // survive a server restart; this scenario's load reconnects instead.
  await ctx.stopChurn()
  const known = new Set((await ctx.activity()).map(r => r.id))
  const load = new Load(ctx)
  await until('load commits', async () => load.committed > 20, 30_000)
  // The one DDL of the run, applied on a healthy stream before the fault.
  await ctx.sql("ALTER TABLE widgets ADD COLUMN note VARCHAR(16) NOT NULL DEFAULT 'n'")
  await until('replica follows the load', async () => Number((await ctx.replicaRows('SELECT COUNT(*) FROM beats'))[0][0]) > 30)
  const measure: Measure = { scenario: ctx.scenario.slug, fault, faultAt: 0, unhealthyStates: [], peakLagMs: 0, errorRuns: 0,
    exportedErrors: [], exportedWarnings: [], recoveryEvents: [], tables: {} }
  const reportsBefore = ctx.reports.length
  const watch = new Watch(ctx, load, measure, known)
  measure.faultAt = Date.now()
  try {
    await inject(ctx, measure, load)
    measure.sourceBackAt ??= Date.now()
    ctx.sourceConnection.destroy()
    ctx.sourceConnection = await ctx.source.connect(ctx.schema)
    load.mark()
    // Recovery is the replica holding a heartbeat the source committed after
    // it came back: no request, restart or repair from outside.
    await until('replication recovers by itself', async () => measure.recoveredAt !== undefined, 300_000)
    // Let the stream settle on the recovered source before the exact diff.
    await Bun.sleep(3_000)
  } finally {
    await watch.stop()
    await load.stop()
  }
  // The exporter sends in batches: on a quiet two seconds, or every hundred
  // lines while debug logging keeps it busy, so the recovery line reaches
  // the collector some time after the process wrote it. Read the reports
  // once it has, or once the wait proves it never will.
  const recovery = /^replication\.recovered /
  await until('the recovery report is delivered', async () => ctx.reports.slice(reportsBefore).some(r => recovery.test(r.message)), 30_000).catch(() => {})
  const reports = ctx.reports.slice(reportsBefore)
  measure.exportedErrors = reports.filter(r => r.level === 'error').map(r => r.message)
  measure.exportedWarnings = reports.filter(r => r.level === 'warn').map(r => r.message)
  // The stream's recovery: a copy the outage cut short releases the
  // database, so the stream fails with the source and reports its return.
  measure.recoveryEvents = reports.filter(r => recovery.test(r.message)).map(r => r.message)
  await ctx.converge(`${fault}-recovered`)
  const [source, replica] = [await tableDigest(ctx, false), await tableDigest(ctx, true)]
  for (const [table, digest] of Object.entries(source)) {
    const other = replica[table] ?? { rows: -1, sha256: 'missing' }
    measure.tables[table] = { rows: digest.rows, sha256: digest.sha256, replicaRows: other.rows, replicaSha256: other.sha256 }
  }
  writeFileSync(join(ctx.artifactDir, 'measure.json'), JSON.stringify(measure, null, 2))
  const seconds = (ms?: number) => ms === undefined ? 'never' : `${(ms / 1000).toFixed(1)}s`
  const summary = `unhealthy after ${seconds(measure.firstUnhealthyAt === undefined ? undefined : measure.firstUnhealthyAt - measure.faultAt)}; `
    + `source down ${seconds((measure.sourceBackAt ?? measure.faultAt) - measure.faultAt)}; `
    + `recovered ${seconds(measure.recoveredAt! - (measure.sourceBackAt ?? measure.faultAt))} after the source returned; `
    + `peak lag ${seconds(measure.peakLagMs)}; error runs ${measure.errorRuns}; exported errors ${measure.exportedErrors.length}; `
    + `exported warnings ${measure.exportedWarnings.length}; recovery events ${measure.recoveryEvents.length}; states ${measure.unhealthyStates.join(' ') || '-'}`
  ctx.check(`lifecycle:${fault}:recovered-without-action`, measure.recoveredAt !== undefined, summary)
  if (promptMs !== undefined) {
    const waited = measure.recoveredAt! - (measure.sourceBackAt ?? measure.faultAt)
    ctx.check(`lifecycle:${fault}:stream-not-held`, waited <= promptMs, `${(waited / 1000).toFixed(1)}s after the source returned; limit ${(promptMs / 1000).toFixed(1)}s`)
  }
  const mismatched = Object.entries(measure.tables).filter(([, t]) => t.rows !== t.replicaRows || t.sha256 !== t.replicaSha256)
  ctx.check(`lifecycle:${fault}:counts-and-checksums`, mismatched.length === 0,
    Object.entries(measure.tables).map(([name, t]) => `${name} ${t.rows}/${t.replicaRows} ${t.sha256}${t.sha256 === t.replicaSha256 ? '' : `!=${t.replicaSha256}`}`).join('; '))
  // A routine outage that healed by itself is not an incident: it is
  // reported as warnings and one recovery event, never as an error.
  const strict = process.env.PINTAIL_RECOVERY_LIFECYCLE_REPORTING !== 'observe'
  const quiet = measure.exportedErrors.length === 0 && measure.recoveryEvents.length === 1
  if (strict) ctx.check(`lifecycle:${fault}:reported-as-transient`, quiet,
    `errors=${JSON.stringify(measure.exportedErrors.slice(0, 6))}; recovery=${JSON.stringify(measure.recoveryEvents)}`)
  else ctx.checks.push({ scenario: ctx.scenario.slug, area: ctx.scenario.area, check: `lifecycle:${fault}:reported-as-transient`, status: quiet ? 'PASS' : 'WARN',
    detail: `errors=${JSON.stringify(measure.exportedErrors.slice(0, 6))}; recovery=${JSON.stringify(measure.recoveryEvents)}` })
  await ctx.startChurn()
}

/**
 * Restart the source while the stream reprobes it after a DDL. The proxy in
 * front of Pintail's connections holds the reprobe's first query, the server
 * restarts under it, and the held query is then released onto a connection
 * the shutdown already closed: the reprobe fails exactly as a restart that
 * lands mid-reprobe makes it fail, every run.
 */
const restartAfterDdl: Fault = async (ctx, measure) => {
  ctx.proxy!.holdOnQuery(/information_schema\.(TABLES|COLUMNS)/i)
  await ctx.sql('ALTER TABLE widgets ADD COLUMN extra INT NOT NULL DEFAULT 7')
  await until('reprobe reaches the source', async () => !!ctx.proxy!.heldQuery, 30_000)
  ctx.checks.push({ scenario: ctx.scenario.slug, area: ctx.scenario.area, check: 'lifecycle:reprobe-held', status: 'PASS', detail: ctx.proxy!.heldQuery.slice(0, 120) })
  await ctx.source.stopServer()
  ctx.proxy!.releaseQuery()
  await Bun.sleep(1_000)
  await ctx.source.startServer()
  measure.sourceBackAt = Date.now()
  await until('reprobe failure witnessed', async () => ctx.logLines(/reprobe failed/i).length > 0, 30_000)
  ctx.checks.push({ scenario: ctx.scenario.slug, area: ctx.scenario.area, check: 'lifecycle:reprobe-interrupted-witness', status: 'PASS', detail: ctx.logLines(/reprobe failed/i)[0]?.slice(0, 240) })
}

/**
 * Restart the source while a table whose row images outgrew its schema is
 * dealt with. The ALTER is kept out of the binary log, so the stream meets
 * the wider row with no statement to explain it. The source's present shape
 * is no evidence of the shape the row was written in, so the table is
 * copied again rather than read by a guess; the proxy holds the next look at
 * the source's catalogue while the server stops under it.
 */
const restartDuringDriftReprobe: Fault = async (ctx, measure) => {
  ctx.proxy!.holdOnQuery(/information_schema\.(TABLES|COLUMNS)/i)
  await ctx.sql('SET SESSION sql_log_bin=0; ALTER TABLE widgets ADD COLUMN hidden INT NOT NULL DEFAULT 5; SET SESSION sql_log_bin=1')
  await until('drift re-probe reaches the source', async () => !!ctx.proxy!.heldQuery, 30_000)
  ctx.checks.push({ scenario: ctx.scenario.slug, area: ctx.scenario.area, check: 'lifecycle:drift-reprobe-held', status: 'PASS', detail: ctx.proxy!.heldQuery.slice(0, 120) })
  await ctx.source.stopServer()
  ctx.proxy!.releaseQuery()
  await Bun.sleep(1_000)
  await ctx.source.startServer()
  measure.sourceBackAt = Date.now()
}

export const restartScenarios: Scenario[] = [
  { slug: 'source-restart', area: 'outage', ownSource: true, collectReports: true, seed: seedLifecycle,
    promise: 'crates/pintail-api/src/supervisor.rs: a restarted source is resumed from the checkpoint',
    run: ctx => lifecycle(ctx, 'restart', async () => { await ctx.source.restartServer() }) },
  { slug: 'source-stop-60s', area: 'outage', ownSource: true, collectReports: true, seed: seedLifecycle,
    promise: 'crates/pintail-api/src/supervisor.rs: a minute without a source is caught up',
    run: ctx => lifecycle(ctx, 'stop-60s', async (_ctx, measure) => {
      await ctx.source.stopServer()
      await Bun.sleep(Number(process.env.PINTAIL_RECOVERY_STOP_SECONDS ?? 60) * 1000)
      await ctx.source.startServer()
      measure.sourceBackAt = Date.now()
    }) },
  { slug: 'source-restart-during-resnapshot', area: 'operator', ownSource: true, collectReports: true, seed: seedLifecycleBig,
    promise: 'crates/pintail-api/src/controls.rs: an interrupted table copy finishes by itself',
    run: ctx => lifecycle(ctx, 'restart-during-resnapshot', async () => {
      await operatorApi(ctx, `${ctx.path}/tables/big/resync`, { method: 'POST' })
      await until('table copy in progress', async () => (await ctx.status()).tables.some(t => t.name === 'big' && /snapshot|resync|copy/.test(t.state)), 30_000)
      await Bun.sleep(300)
      await ctx.source.restartServer()
    }, 2_000) },
  { slug: 'source-restart-during-reprobe', area: 'outage', ownSource: true, proxy: true, collectReports: true, seed: seedLifecycle,
    promise: 'crates/pintail-cdc/src/lib.rs: a reprobe the source shut down under is retried',
    run: ctx => lifecycle(ctx, 'restart-during-reprobe', restartAfterDdl) },
  { slug: 'source-sigkill', area: 'outage', ownSource: true, collectReports: true, seed: seedLifecycle,
    promise: 'crates/pintail-api/src/supervisor.rs: a source that crashed is resumed after its crash recovery',
    run: ctx => lifecycle(ctx, 'sigkill', async (_ctx, measure) => {
      await ctx.source.killServer()
      await Bun.sleep(2_000)
      await ctx.source.startServer()
      measure.sourceBackAt = Date.now()
    }) },
  { slug: 'source-restart-during-drift-reprobe', area: 'outage', ownSource: true, proxy: true, collectReports: true, seed: seedLifecycle,
    promise: 'crates/pintail-cdc/src/lib.rs: a row image no schema statement explains is never read by a guess at its shape: the table is copied again, once and by itself, also when the source restarts under it, and that is reported as one warning',
    run: async ctx => {
      const copies = () => ctx.logLines(/snapshot table start .*table=widgets /).length
      const before = copies()
      await lifecycle(ctx, 'restart-during-drift-reprobe', restartDuringDriftReprobe)
      // lifecycle: no error reported, the other tables go on, every table
      // ends with the source's rows.
      ctx.check('lifecycle:restart-during-drift-reprobe:copied-once', copies() - before === 1, `${copies() - before} copies of widgets`)
      const warned = ctx.reports.filter(r => r.level === 'warn' && /^table copied again .*table=widgets:/.test(r.message))
      ctx.check('lifecycle:restart-during-drift-reprobe:one-warning', warned.length === 1, warned.map(r => r.message.slice(0, 200)).join(' | ') || 'none')
    } },
]
