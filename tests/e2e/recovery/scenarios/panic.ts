import { dsnHost } from '../../lib'
import { operatorApi, until, type Context, type Mode, type Scenario } from '../harness'

const promise = 'crates/pintail-api/src/state.rs: a job slot is given up however its job ends'
const state = async (ctx: Context) => (await ctx.status()).state
const panicked = (error?: string) => /^panicked: failpoint /.test(error ?? '')

/** The job in the way of everything else dies in-process; nothing restarts it but the supervisor. */
async function once(ctx: Context, fault: string, act: () => Promise<void> = async () => {}) {
  const site = fault.split('@')[0]
  await ctx.restart(`${fault}=panic`)
  const generation = ctx.restartCount
  await act()
  await ctx.fired(site, 'panic')
  let run: { kind: string; error?: string } | undefined
  await until('the job is in the history as failed', async () => !!(run = (await ctx.activity()).find(r => r.status === 'error' && /panicked/.test(r.error ?? ''))))
  ctx.check('panic:run-says-why', true, JSON.stringify(run))
  const before = new Set((await ctx.activity()).map(r => r.id))
  await until('a later cycle completes by itself', async () =>
    (await ctx.activity()).some(r => !before.has(r.id) && r.kind === ctx.mode && r.status === 'completed'))
  await until('the database is live again', async () => ['streaming', 'polling'].includes(await state(ctx)))
  ctx.check('panic:same-process-goes-on', ctx.alive && ctx.restartCount === generation)
}

/**
 * Every change-capture cycle that applies a row panics. A second database, on
 * polling, never reaches that code: it has to keep following its source.
 */
async function everyTime(ctx: Context) {
  const other = `${ctx.schema}_other`
  await ctx.sql(`CREATE DATABASE \`${other}\`; CREATE TABLE \`${other}\`.notes(id BIGINT PRIMARY KEY, body VARCHAR(16)); INSERT INTO \`${other}\`.notes VALUES(1,'a')`)
  const { id } = await operatorApi<{ id: string }>(ctx, '/api/databases', { method: 'POST', body: { name: other, mode: 'polling',
    dsn: `mysql://pintail:pintail@${dsnHost(ctx.source.host)}:${ctx.source.port}/${other}`, poll_interval_seconds: 1, reconcile_interval_seconds: 5 } })
  await operatorApi(ctx, `/api/databases/${id}/probe`)
  await operatorApi(ctx, `/api/databases/${id}/snapshot`, { method: 'POST', body: { force: false } })
  const mirrored = async (row: number) => {
    try { return (await operatorApi<{ rows: unknown[] }>(ctx, '/api/query', { method: 'POST', body: { db: id, sql: `SELECT id FROM notes WHERE id=${row}` } })).rows.length === 1 }
    catch { return false }
  }
  await until('the other database is mirrored', () => mirrored(1))

  await ctx.restart('cdc.after_ingest@*=panic')
  await ctx.fired('cdc.after_ingest', 'panic')
  await until('the panic is a failed cycle', async () => await state(ctx) === 'error')
  const started = Date.now()
  const hits = () => ctx.logLines(/failpoint cdc\.after_ingest hit /).length
  const first = hits()
  const states = new Map<string, number>()
  for (let row = 2; row <= 6; row++) {
    await ctx.sql(`INSERT INTO \`${other}\`.notes VALUES(${row},'b')`)
    await until('the other database goes on', () => mirrored(row), 20_000)
    const now = await state(ctx); states.set(now, (states.get(now) ?? 0) + 1)
    await Bun.sleep(400)
  }
  const elapsed = Date.now() - started
  ctx.check('panic:other-database-follows', true, `${elapsed}ms`)
  ctx.check('panic:never-reads-streaming', states.size === 1 && states.has('error'), JSON.stringify([...states]))
  const failed = (await ctx.activity()).filter(r => r.kind === 'cdc' && panicked(r.error))
  ctx.check('panic:each-cycle-is-a-failed-run', failed.length >= 2, `${failed.length} runs`)
  // The harness runs the supervisor every 250 ms.
  ctx.check('panic:retried-at-the-cadence', hits() - first >= 2 && hits() - first <= elapsed / 250 + 2, `${hits() - first} in ${elapsed}ms`)
  const tables = (await ctx.status()).tables
  ctx.check('panic:tables-say-why', tables.some(t => panicked(t.last_error)), JSON.stringify(tables.map(t => [t.state, t.last_error])))
  await operatorApi(ctx, `/api/databases/${id}`, { method: 'DELETE' })
  await ctx.sql(`DROP DATABASE \`${other}\``)
  await ctx.restart()
}

const single = (slug: string, mode: Mode, fault: string): Scenario =>
  ({ slug, area: mode === 'polling' ? 'poll' : 'cdc', mode, promise, run: ctx => once(ctx, fault) })

export const panicScenarios: Scenario[] = [
  { slug: 'panic-every-cycle', area: 'operator', promise, run: everyTime },
  single('panic-cdc-ingest', 'cdc', 'cdc.after_ingest'),
  single('panic-cdc-checkpoint', 'cdc', 'cdc.before_checkpoint_commit'),
  single('panic-wal-sync', 'cdc', 'store.wal.before_sync@5'),
  single('panic-poll-ingest', 'polling', 'poll.after_ingest'),
  { slug: 'panic-table-resync', area: 'operator', promise, run: ctx => once(ctx, 'snapshot.chunk.after_ingest', () =>
    operatorApi(ctx, `${ctx.path}/tables/accounts/resync`, { method: 'POST' })) },
]
