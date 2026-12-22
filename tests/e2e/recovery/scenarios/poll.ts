import { operatorApi, until, type Context, type Scenario } from '../harness'
import { metadataError } from './cdc'
import { dsnHost } from '../../lib'

async function strategies(ctx: Context) {
  await until('polling checkpoint exists', async () => (await ctx.activity()).some(r => r.kind === 'polling' && r.status === 'completed'))
  await ctx.stop()
  const state = ctx.durable('poll-strategies')
  const accounts = state.poll_states.find(r => r.table_name === 'accounts')
  ctx.check('poll:cursor-strategy', accounts?.cursor_column === 'updated_at')
  ctx.check('poll:checksum-strategy', state.poll_chunk_states.some(r => r.table_name === 'ledger'))
  const tables = await ctx.rows(`SELECT COUNT(*) FROM information_schema.table_constraints WHERE table_schema='${ctx.schema}' AND table_name='audit' AND constraint_type IN ('PRIMARY KEY','UNIQUE')`)
  ctx.check('poll:keyless-fixture', String(tables[0][0]) === '0')
  return state
}
async function interrupted(ctx: Context, fault: string) {
  const before = await strategies(ctx)
  await ctx.start(fault)
  await ctx.fired(fault.split('@')[0])
  const state = ctx.durable('poll-interrupted')
  ctx.check('poll:retains-durable-poll-state', state.poll_states.length === 3 && state.checkpoints[0]?.kind === 'polling')
  const table = fault.startsWith('poll.append') ? 'audit' : 'ledger'
  const previous = before.poll_states.find(r => r.table_name === table)
  const current = state.poll_states.find(r => r.table_name === table)
  ctx.check('poll:interrupted-table-state-is-old', JSON.stringify(current) === JSON.stringify(previous), table)
  if (fault.startsWith('poll.checksum')) ctx.check('poll:chunk-journal-is-old',
    JSON.stringify(state.poll_chunk_states.filter(r => r.table_name === table)) === JSON.stringify(before.poll_chunk_states.filter(r => r.table_name === table)))
  await ctx.start()
}

interface Standing { caught_up: boolean; watermark: string; unverified_tables?: number; last_cycle_seconds?: number }

/**
 * A row deleted below a cursor table's saved boundary stays readable until
 * the next reconciliation. No pass in between may prove the database current.
 */
async function deleteBeforeReconcile(ctx: Context) {
  await ctx.stopChurn()
  const reconciled = () => ctx.pollStates().find(s => s.table_name === 'accounts')?.last_reconcile_at
  let witnesses = 0
  const wrong: string[] = []
  for (let attempt = 0; attempt < 6 && !witnesses && !wrong.length; attempt++) {
    const id = 700000 + attempt
    await ctx.sql(`INSERT INTO accounts VALUES(${id},'to-delete',1.00,NOW(6))`)
    const present = async () => (await ctx.replicaRows(`SELECT id FROM accounts WHERE id=${id}`)).length === 1
    await until('row mirrored', present)
    const before = reconciled()
    await until('a reconciliation just ended', async () => reconciled() !== before)
    await ctx.sql(`DELETE FROM accounts WHERE id=${id}`)
    const deleted = Date.now()
    while (await present()) {
      const { replication } = await ctx.status() as unknown as { replication: Standing }
      // Judge only a pass that started after the delete, by a wide margin.
      const passAge = (replication.last_cycle_seconds ?? Infinity) * 1000
      if (Date.now() - deleted - passAge > 700 && await present()) {
        witnesses++
        if (replication.caught_up) wrong.push(JSON.stringify(replication))
      }
      await Bun.sleep(50)
    }
  }
  ctx.check('poll:stale-row-witnessed', witnesses > 0, `${witnesses} samples`)
  ctx.check('poll:stale-row-is-not-caught-up', wrong.length === 0, `${wrong.length}/${witnesses}: ${wrong[0] ?? ''}`)
  await until('a reconciling pass proves the database current', async () =>
    (await ctx.status() as unknown as { replication: Standing }).replication.caught_up)
  await ctx.startChurn()
}

/**
 * A nightly job drops a table and makes it again. The poll in between finds
 * it gone: the others go on, and it is followed again once it is back.
 */
async function droppedAndMadeAgain(ctx: Context) {
  const standing = async (name: string) => (await ctx.status()).tables.find(table => table.name === name)?.state
  // Polled before every other table, and by a cursor past all the new rows.
  await ctx.sql(`CREATE TABLE a_report(id BIGINT PRIMARY KEY, total INT, updated_at DATETIME(6) NOT NULL); INSERT INTO a_report VALUES(1,10,'2037-01-01'),(2,20,'2037-01-01')`)
  await ctx.api(`${ctx.path}/probe`)
  await ctx.stopChurn()
  await ctx.converge('report')
  await ctx.sql(`DROP TABLE a_report; INSERT INTO ledger(id,account_id,amount,note) VALUES(910000,1,1.00,'after the drop')`)
  const reached = async (id: number) => (await ctx.replicaRows(`SELECT id FROM ledger WHERE id=${id}`)).length === 1
  await until('the other tables go on', () => reached(910000), 20_000)
  // The drop can fall between its poll and the one of `ledger` in one cycle.
  await until('the next cycle finds it gone', async () => await standing('a_report') !== 'polling', 5_000).catch(() => {})
  ctx.check('poll:dropped-table-is-retired', await standing('a_report') === 'excluded', await standing('a_report'))
  const kept = await ctx.replicaRows('SELECT id FROM a_report ORDER BY id')
  ctx.check('poll:dropped-table-keeps-its-rows', kept.length === 2, JSON.stringify(kept))
  await ctx.sql(`CREATE TABLE a_report(id BIGINT PRIMARY KEY, label VARCHAR(16), total INT, updated_at DATETIME(6) NOT NULL); INSERT INTO a_report VALUES(2,'new',21,NOW(6)),(3,'new',30,NOW(6))`)
  // While the other tables keep changing.
  await ctx.startChurn()
  await until('it is followed again', async () => await standing('a_report') === 'polling', 30_000)
  await ctx.stopChurn()
  await ctx.converge('report-made-again')
  await ctx.sql(`INSERT INTO a_report VALUES(4,'later',40,NOW(6)); DELETE FROM a_report WHERE id=2`)
  await ctx.converge('report-followed')
  await ctx.startChurn()
}

/**
 * A table dropped for good costs itself only: the tables before and behind it
 * are polled in the very cycle that finds it gone, and it is retired once.
 */
async function droppedBetweenOthers(ctx: Context, copyPanics: boolean) {
  const tables = async () => (await ctx.status()).tables
  const standing = async () => (await tables()).find(table => table.name === 'b_report')?.state
  await ctx.sql(`CREATE TABLE b_report(id BIGINT PRIMARY KEY, total INT); INSERT INTO b_report VALUES(1,10),(2,20)`)
  await ctx.api(`${ctx.path}/probe`)
  await ctx.stopChurn()
  await ctx.converge('report')
  if (copyPanics) {
    await ctx.restart('snapshot.chunk.after_ingest=panic')
    await operatorApi(ctx, `${ctx.path}/tables/accounts/resync`, { method: 'POST' })
    await until('the copy panicked', async () => ctx.logLines(/failpoint snapshot\.chunk\.after_ingest hit 1: panic/).length > 0)
  }
  const known = new Set((await ctx.activity()).map(run => run.id))
  await ctx.sql(`DROP TABLE b_report; INSERT INTO accounts VALUES(910000,'before it',1.00,NOW(6));
    INSERT INTO ledger(id,account_id,amount,note) VALUES(910000,1,1.00,'behind it')`)
  // An operator's probe does not hide the table from the poll that retires it.
  if (!copyPanics) await ctx.api(`${ctx.path}/probe`)
  const states = new Set<string>()
  const has = async (table: string) => (await ctx.replicaRows(`SELECT id FROM ${table} WHERE id=910000`).catch(() => [])).length === 1
  await until('the tables on both sides go on', async () => {
    states.add((await ctx.status()).state)
    return await has('accounts') && await has('ledger')
  }, 45_000)
  const failed = async () => (await ctx.activity()).filter(run => !known.has(run.id) && run.kind === 'polling' && run.status === 'error')
  ctx.check('poll:gone:no-cycle-failed', (await failed()).length === 0, JSON.stringify((await failed())[0]))
  // The drop can fall between its poll and the one of `ledger`; the next cycle
  // shows both others before it comes to this one.
  await until('that cycle finds it gone', async () => await standing() !== 'polling', 5_000).catch(() => {})
  ctx.check('poll:gone:retired', await standing() === 'excluded', await standing())
  // Its rows are served until a probe has been taken without it, and an
  // operator's was; a copy that is tried again takes one at its own time.
  const served = () => ctx.replicaRows('SELECT id FROM b_report ORDER BY id').then(rows => rows.join(), error => String(error))
  if (!copyPanics) ctx.check('poll:gone:not-served-after-the-probe-before-it', /unknown table/.test(await served()), await served())
  // Neither a probe, another table's copy nor a restart brings it back.
  await ctx.api(`${ctx.path}/probe`)
  ctx.check('poll:gone:not-served-after-a-probe', /unknown table/.test(await served()), await served())
  await operatorApi(ctx, `${ctx.path}/tables/ledger/resync`, { method: 'POST' })
  await until('the other copy ends', async () => (await tables()).every(table => ['polling', 'excluded'].includes(table.state)))
  await ctx.restart()
  await ctx.sql(`INSERT INTO ledger(id,account_id,amount,note) VALUES(910001,1,1.00,'after the restart')`)
  await until('the others match', async () => await ctx.compareExact() === undefined)
  ctx.check('poll:gone:stays-retired', await standing() === 'excluded', await standing())
  await operatorApi(ctx, `${ctx.path}/tables/b_report`, { method: 'DELETE' })
  await ctx.converge('removed')
  ctx.check('poll:gone:no-cycle-failed-later', (await failed()).length === 0, JSON.stringify((await failed())[0]))
  ctx.check('poll:gone:never-in-error', !states.has('error'), [...states].join())
  await ctx.startChurn()
}

/**
 * Every table has a key, and changes between any two polls: each poll
 * reconciles what it reads, so that no reconciliation is ever due. An added
 * column and a table made again are seen all the same.
 */
async function changesSeenWhileBusy(ctx: Context) {
  const other = `${ctx.schema}_busy`
  // One that rests would make a reconciliation due for all.
  let busy = ['k_one', 'k_two', 'k_gone']
  ctx.additionalSchemas.add(other)
  await ctx.sql(`CREATE DATABASE \`${other}\``)
  const source = await ctx.source.connect(other)
  let on = true, writes = 0
  let writer = Promise.resolve()
  try {
    for (const table of busy) {
      await source.query(`CREATE TABLE ${table}(id BIGINT PRIMARY KEY, n BIGINT NOT NULL); INSERT INTO ${table} VALUES(1,0),(2,0)`)
    }
    const { id } = await operatorApi<{ id: string }>(ctx, '/api/databases', { method: 'POST', body: { name: other, mode: 'polling',
      dsn: `mysql://pintail:pintail@${dsnHost(ctx.source.host)}:${ctx.source.port}/${other}`, poll_interval_seconds: 1, reconcile_interval_seconds: 5 } })
    await operatorApi(ctx, `/api/databases/${id}/probe`)
    await operatorApi(ctx, `/api/databases/${id}/snapshot`, { method: 'POST', body: { force: false } })
    const states = async () => new Map((await operatorApi<{ tables: Array<{ name: string; state: string }> }>(ctx, `/api/databases/${id}/snapshot/status`)).tables.map(table => [table.name, table.state]))
    const read = (sql: string) => operatorApi<{ rows: unknown[][] }>(ctx, '/api/query', { method: 'POST', body: { db: id, sql } })
      .then(answer => answer.rows.map(row => row.join(' ')).join(), error => String(error).slice(0, 200))
    await until('every table is polled', async () => { const now = [...(await states()).values()]; return now.length === 3 && now.every(state => state === 'polling') }, 40_000)
    writer = (async () => {
      const connection = await ctx.source.connect(other)
      try { while (on) { writes++; for (const table of busy) await connection.query(`UPDATE ${table} SET n=${writes} WHERE id=1`); await Bun.sleep(100) } }
      finally { connection.destroy() }
    })()
    await Bun.sleep(6_000)

    await source.query('ALTER TABLE k_two ADD COLUMN extra INT NOT NULL DEFAULT 7')
    const column = () => read('SELECT id, extra FROM k_two ORDER BY id')
    await until('the added column arrives', async () => await column() === '1 7,2 7', 30_000).catch(() => {})
    ctx.check('poll:busy:added-column', await column() === '1 7,2 7', await column())

    busy = busy.filter(table => table !== 'k_gone')
    await Bun.sleep(500)
    await source.query('DROP TABLE k_gone')
    await until('the dropped table is retired', async () => (await states()).get('k_gone') === 'excluded', 15_000)
    await source.query('CREATE TABLE k_gone(id BIGINT PRIMARY KEY, body VARCHAR(8)); INSERT INTO k_gone VALUES(2,\'again\'),(3,\'again\')')
    const again = () => read('SELECT id, body FROM k_gone ORDER BY id')
    await until('it is followed again', async () => await again() === '2 again,3 again', 30_000).catch(() => {})
    ctx.check('poll:busy:made-again', await again() === '2 again,3 again', `${await again()}; ${(await states()).get('k_gone')}`)
    const before = writes
    await until('the others are still followed', async () => Number(await read('SELECT n FROM k_one WHERE id=1')) >= before, 15_000)
    on = false; await writer
    await operatorApi(ctx, `/api/databases/${id}`, { method: 'DELETE' })
  } finally { on = false; await writer.catch(() => {}); source.destroy() }
}

/**
 * A paused table is not reconciled, and its last time grows old. That is no
 * reason to read the source's schema and reconcile the others in every cycle.
 */
async function pausedTableCostsNothing(ctx: Context) {
  const probes = () => ctx.logLines(new RegExp(`probe start db=${ctx.schema} `)).length
  ctx.check('poll:paused:probes-are-counted', probes() > 0)
  await operatorApi(ctx, `${ctx.path}/tables/ledger/pause`, { method: 'POST' })
  // Longer than the interval of five seconds.
  await Bun.sleep(8_000)
  const [before, first] = [probes(), Date.now()]
  await Bun.sleep(25_000)
  const [read, seconds] = [probes() - before, (Date.now() - first) / 1000]
  ctx.check('poll:paused:one-look-an-interval', read >= 1 && read <= seconds / 5 + 1, `${read} in ${seconds} s`)
  await operatorApi(ctx, `${ctx.path}/tables/ledger/resume`, { method: 'POST' })
}

/** crates/pintail-poll/src/lib.rs:238 (run_poll_cycle): every changed WAL precedes its cursor/version commit. */
export const pollScenarios: Scenario[] = [
  ...[
    ['poll-after-ingest', 'poll.after_ingest@3'],
    ['poll-before-state-commit', 'poll.before_state_commit@3'],
    ['poll-append-after-reset', 'poll.append.after_reset'],
    ['poll-checksum-before-chunk-commit', 'poll.checksum.before_chunk_commit'],
  ].map(([slug, fault]) => ({ slug, area: 'poll' as const, mode: 'polling' as const,
    promise: 'crates/pintail-poll/src/lib.rs: run_poll_cycle durability', run: (ctx: Context) => interrupted(ctx, fault) })),
  { slug: 'poll-delete-before-reconcile', area: 'poll', mode: 'polling', promise: 'crates/pintail-api/src/supervisor.rs: a cursor pass does not prove a table current', run: deleteBeforeReconcile },
  { slug: 'poll-table-dropped-and-made-again', area: 'poll', mode: 'polling', promise: 'crates/pintail-poll/src/lib.rs: a table the source no longer has does not stop the others', run: droppedAndMadeAgain },
  ...[false, true].map(panics => ({ slug: `poll-dropped-between-others${panics ? '-copy-panics' : ''}`, area: 'operator' as const, mode: 'polling' as const,
    promise: 'crates/pintail-poll/src/lib.rs: a table the source no longer has does not stop the others', run: (ctx: Context) => droppedBetweenOthers(ctx, panics) })),
  { slug: 'poll-changes-seen-while-busy', area: 'operator', mode: 'polling', promise: 'crates/pintail-api/src/supervisor.rs: a look at the source that no due reconciliation decides', run: changesSeenWhileBusy },
  { slug: 'poll-paused-table-costs-nothing', area: 'operator', mode: 'polling', promise: 'crates/pintail-api/src/supervisor.rs: only what is polled makes a reconciliation due', run: pausedTableCostsNothing },
  { slug: 'poll-meta-commit-error', area: 'poll', mode: 'polling', promise: 'crates/pintail-poll/src/lib.rs: atomic poll state', run: metadataError },
]
