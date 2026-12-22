import { dsnHost } from '../../lib'
import { operatorApi, until, type Context, type Scenario } from '../harness'

type Action = 'error' | 'panic'
const promise = 'crates/pintail-api/src/snapshot.rs: a copy that did not finish is started again, and nothing replicates into it'

/**
 * Two keyless tables join a live mirror in one copy, and the copy ends after
 * the first is whole. The stream stands before that copy: read as whole and
 * without its fence, the first table gets its newest rows twice.
 */
async function partial(ctx: Context, action: Action) {
  const settings = (exclude: string[]) => operatorApi(ctx, ctx.path, { method: 'PUT', body: { name: ctx.schema, mode: 'cdc',
    keyless_policy: 'auto_resync', poll_interval_seconds: 1, reconcile_interval_seconds: 5, exclude_tables: exclude } })
  await settings(['notes_a', 'notes_b'])
  // The cycle that is following the stream still has the settings before.
  await ctx.restart()
  await ctx.sql('CREATE TABLE notes_a(n BIGINT, body VARCHAR(16)); CREATE TABLE notes_b(n BIGINT, body VARCHAR(16))')
  const writer = await ctx.source.connect(ctx.schema)
  let writing = true, written = 0
  const writes = (async () => {
    while (writing) { const n = ++written; await writer.query(`INSERT INTO notes_a VALUES(${n},'a'); INSERT INTO notes_b VALUES(${n},'b')`) }
  })()
  try {
    await until('rows to copy', async () => written > 50)
    await ctx.restart(`snapshot.table.before_complete@2=${action}`)
    ctx.check('copy:both-tables-are-new', !(await ctx.status()).tables.some(t => /^notes_/.test(t.name)))
    await operatorApi(ctx, `${ctx.path}/probe`)
    await settings([])
    await operatorApi(ctx, `${ctx.path}/snapshot`, { method: 'POST', body: { force: false } }).catch(error => {
      // The supervisor saw the missing tables first and has the same copy running.
      if (!String(error).includes('HTTP 409:')) throw error
    })
    await ctx.fired('snapshot.table.before_complete', action)
    await until('the copy failed', async () => (await ctx.activity()).some(r => r.kind === 'snapshot' && r.status === 'error'))
    await until('both tables are live', async () =>
      (await ctx.status()).tables.filter(t => /^notes_/.test(t.name) && t.state === 'streaming').length === 2)
  } finally { writing = false; await writes; writer.destroy() }
  await ctx.stopChurn()
  await ctx.converge('after the copy that failed')
  ctx.check('copy:no-row-arrived-twice', true, `${written} rows`)
  await ctx.startChurn()
}

/** The first snapshot of a polling database fails before it has registered a table. */
async function first(ctx: Context, action: Action) {
  const other = `${ctx.schema}_other`
  await ctx.sql(`CREATE DATABASE \`${other}\`; CREATE TABLE \`${other}\`.notes(id BIGINT PRIMARY KEY, body VARCHAR(16)); INSERT INTO \`${other}\`.notes VALUES(1,'a')`)
  await ctx.restart(`snapshot.before_targets=${action}`)
  const { id } = await operatorApi<{ id: string }>(ctx, '/api/databases', { method: 'POST', body: { name: other, mode: 'polling',
    dsn: `mysql://pintail:pintail@${dsnHost(ctx.source.host)}:${ctx.source.port}/${other}`, poll_interval_seconds: 1, reconcile_interval_seconds: 5 } })
  await operatorApi(ctx, `/api/databases/${id}/probe`)
  await operatorApi(ctx, `/api/databases/${id}/snapshot`, { method: 'POST', body: { force: false } })
  await ctx.fired('snapshot.before_targets', action)
  const seen: string[] = []
  await until('the first snapshot landed by itself', async () => {
    const status = await operatorApi<{ state: string; tables: Array<{ state: string }> }>(ctx, `/api/databases/${id}/snapshot/status`)
    const now = `${status.state} with ${status.tables.length} tables`
    if (seen.at(-1) !== now) seen.push(now)
    return status.state === 'polling' && status.tables.length === 1 && status.tables[0].state === 'polling'
  }, 40_000).catch(error => { throw new Error(`${error}; seen: ${seen.join(', ')}`) })
  ctx.check('copy:never-healthy-without-tables', !seen.includes('polling with 0 tables'), seen.join(', '))
  await operatorApi(ctx, `/api/databases/${id}`, { method: 'DELETE' })
  await ctx.sql(`DROP DATABASE \`${other}\``)
  await ctx.restart()
}

/** A forced snapshot has dropped the position and the tables, and fails before it has new ones. */
async function forced(ctx: Context, action: Action) {
  await ctx.restart(`snapshot.before_targets=${action}`)
  const known = new Set((await ctx.activity()).map(r => r.id))
  const deadline = Date.now() + 30_000
  while (true) {
    try { await operatorApi(ctx, `${ctx.path}/snapshot`, { method: 'POST', body: { force: true } }); break }
    catch (error) { if (!String(error).includes('HTTP 409:') || Date.now() > deadline) throw error; await Bun.sleep(100) }
  }
  await ctx.fired('snapshot.before_targets', action)
  await until('a second full copy landed by itself', async () => (await ctx.status()).state === 'streaming'
    && (await ctx.activity()).some(r => !known.has(r.id) && r.kind === 'snapshot' && r.status === 'completed'), 60_000)
  const runs = (await ctx.activity()).filter(r => !known.has(r.id))
  const absent = runs.filter(r => /position is absent/.test(r.error ?? ''))
  ctx.check('copy:no-cycle-without-a-position', absent.length === 0, `${absent.length} of ${runs.length} runs`)
}

const each = (slug: string, run: (ctx: Context, action: Action) => Promise<void>): Scenario[] =>
  (['error', 'panic'] as const).map(action => ({ slug: `${slug}-${action}`, area: 'operator', promise, run: ctx => run(ctx, action) }))
export const copyScenarios: Scenario[] = [...each('copy-partial', partial), ...each('copy-first', first), ...each('copy-forced', forced)]
