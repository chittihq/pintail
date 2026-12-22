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
  // Compares every table by value and multiplicity: a row held twice fails here.
  await ctx.converge(`after the copy that failed, with ${written} rows`)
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

/**
 * A forced snapshot has dropped the position and the tables, and fails: before
 * it has new ones, or after its first table. The churn goes on writing to the
 * keyless table, which must not get those rows twice.
 */
async function forced(ctx: Context, action: Action, site = 'snapshot.before_targets') {
  await ctx.restart(`${site}=${action}`)
  const known = new Set((await ctx.activity()).map(r => r.id))
  const deadline = Date.now() + 30_000
  while (true) {
    try { await operatorApi(ctx, `${ctx.path}/snapshot`, { method: 'POST', body: { force: true } }); break }
    catch (error) { if (!String(error).includes('HTTP 409:') || Date.now() > deadline) throw error; await Bun.sleep(100) }
  }
  await ctx.fired(site, action)
  await until('the copy failed', async () => (await ctx.activity()).some(r => !known.has(r.id) && r.kind === 'snapshot' && r.status === 'error'))
  await until('every table was copied by itself', async () => {
    const now = await ctx.status()
    return now.state === 'streaming' && now.tables.length === 3 && now.tables.every(t => t.state === 'streaming')
  }, 60_000)
  const runs = (await ctx.activity()).filter(r => !known.has(r.id))
  const absent = runs.filter(r => /position is absent/.test(r.error ?? ''))
  ctx.check('copy:no-cycle-without-a-position', absent.length === 0, `${absent.length} of ${runs.length} runs`)
}

/**
 * The first copy of a second database ends after one of its two tables, while
 * the keyless one is written to: the process is killed, or the copy fails.
 */
async function firstLate(ctx: Context, action: Action | 'abort') {
  const other = `${ctx.schema}_other`
  await ctx.sql(`CREATE DATABASE \`${other}\`; CREATE TABLE \`${other}\`.names(id BIGINT PRIMARY KEY, body VARCHAR(16)); INSERT INTO \`${other}\`.names VALUES(1,'a');
    CREATE TABLE \`${other}\`.visits(n BIGINT, body VARCHAR(16)); INSERT INTO \`${other}\`.visits VALUES(0,'a')`)
  await ctx.restart(`snapshot.table.before_complete=${action}`)
  const { id } = await operatorApi<{ id: string }>(ctx, '/api/databases', { method: 'POST', body: { name: other, mode: 'cdc', keyless_policy: 'auto_resync',
    dsn: `mysql://pintail:pintail@${dsnHost(ctx.source.host)}:${ctx.source.port}/${other}`, poll_interval_seconds: 1, reconcile_interval_seconds: 5 } })
  await operatorApi(ctx, `/api/databases/${id}/probe`)
  const writer = await ctx.source.connect(other)
  let writing = true, written = 0
  const writes = (async () => { while (writing) await writer.query(`INSERT INTO visits VALUES(${++written},'b')`) })()
  try {
    await operatorApi(ctx, `/api/databases/${id}/snapshot`, { method: 'POST', body: { force: false } })
    await ctx.fired('snapshot.table.before_complete', action)
    if (action === 'abort') await ctx.start()
    await until('both tables were copied by themselves', async () => {
      const now = await operatorApi<{ state: string; tables: Array<{ state: string }> }>(ctx, `/api/databases/${id}/snapshot/status`)
      return now.state === 'streaming' && now.tables.length === 2 && now.tables.every(t => t.state === 'streaming')
    }, 60_000)
  } finally { writing = false; await writes; writer.destroy() }
  // Every row is the only one with its number, so these three tell a lost row from one held twice.
  const digest = 'SELECT COUNT(*),COUNT(DISTINCT n),COALESCE(SUM(n),0) FROM visits'
  const held = async () => (await operatorApi<{ rows: unknown[][] }>(ctx, '/api/query', { method: 'POST', body: { db: id, sql: digest } })).rows[0].map(String).join()
  // The last write is in, and so is one after it: the cycle that brought it has ended.
  await ctx.sql(`INSERT INTO \`${other}\`.names VALUES(2,'end')`)
  await until('the stream passed the end', async () => (await operatorApi<{ rows: unknown[] }>(ctx, '/api/query', { method: 'POST', body: { db: id, sql: 'SELECT id FROM names WHERE id=2' } })).rows.length === 1)
  const expected = [written + 1, written + 1, written * (written + 1) / 2].join()
  ctx.check('copy:every-row-once', await held() === expected, `rows, numbers and their sum: ${await held()} of ${expected}`)
  await operatorApi(ctx, `/api/databases/${id}`, { method: 'DELETE' })
  await ctx.sql(`DROP DATABASE \`${other}\``)
  await ctx.restart()
}

/**
 * A reset's copy of everything fails when its last table is copied. That one
 * is copied again, and nothing else is read at the source a second time.
 */
async function late(ctx: Context) {
  // Rows written between the attempts would be read, and rightly.
  await ctx.stopChurn()
  const tables = (await ctx.status()).tables.length
  await ctx.restart(`snapshot.table.before_complete@${tables}=error`)
  const deadline = Date.now() + 30_000
  while (true) {
    try { await operatorApi(ctx, `${ctx.path}/reset`, { method: 'POST' }); break }
    catch (error) { if (!String(error).includes('HTTP 409:') || Date.now() > deadline) throw error; await Bun.sleep(100) }
  }
  await ctx.fired('snapshot.table.before_complete', 'error')
  const chunks = () => ctx.logLines(/ snapshot chunk db=/).length
  await until('the first attempt failed', async () => (await ctx.activity()).some(r => r.kind === 'snapshot' && r.status === 'error'))
  const read = chunks()
  ctx.check('copy:first-attempt-read-every-table', read >= tables, `${read} chunks of ${tables} tables`)
  await until('the last table was copied by itself', async () => {
    const now = await ctx.status()
    return now.state === 'streaming' && now.tables.length === tables && now.tables.every(t => t.state === 'streaming')
  }, 60_000)
  ctx.check('copy:only-the-unfinished-table-again', chunks() === read + 1, `${chunks() - read} chunks`)
  await ctx.startChurn()
}

const each = (slug: string, run: (ctx: Context, action: Action) => Promise<void>): Scenario[] =>
  (['error', 'panic'] as const).map(action => ({ slug: `${slug}-${action}`, area: 'operator', promise, run: ctx => run(ctx, action) }))
export const copyScenarios: Scenario[] = [...each('copy-partial', partial), ...each('copy-first', first), ...each('copy-forced', forced),
  ...each('copy-forced-late', (ctx, action) => forced(ctx, action, 'snapshot.table.before_complete')), ...each('copy-first-late', firstLate),
  { slug: 'copy-first-late-abort', area: 'operator', promise, run: ctx => firstLate(ctx, 'abort') },
  { slug: 'copy-reset-fails-late', area: 'operator', promise, run: late }]
