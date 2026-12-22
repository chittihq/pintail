import { until, type Context, type Scenario } from '../harness'
import { metadataError } from './cdc'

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
  // The log is synchronized for the first table with changes, before anything is recorded of it.
  const table = fault.startsWith('poll.append') ? 'audit' : fault === 'store.wal.sync' ? 'accounts' : 'ledger'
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

/** crates/pintail-poll/src/lib.rs:238 (run_poll_cycle): every changed WAL precedes its cursor/version commit. */
export const pollScenarios: Scenario[] = [
  ...[
    ['poll-after-ingest', 'poll.after_ingest@3'],
    ['poll-before-state-commit', 'poll.before_state_commit@3'],
    ['poll-wal-sync-before-state', 'store.wal.sync'],
    ['poll-append-after-reset', 'poll.append.after_reset'],
    ['poll-checksum-before-chunk-commit', 'poll.checksum.before_chunk_commit'],
  ].map(([slug, fault]) => ({ slug, area: 'poll' as const, mode: 'polling' as const,
    promise: 'crates/pintail-poll/src/lib.rs: run_poll_cycle durability', run: (ctx: Context) => interrupted(ctx, fault) })),
  { slug: 'poll-delete-before-reconcile', area: 'poll', mode: 'polling', promise: 'crates/pintail-api/src/supervisor.rs: a cursor pass does not prove a table current', run: deleteBeforeReconcile },
  { slug: 'poll-meta-commit-error', area: 'poll', mode: 'polling', promise: 'crates/pintail-poll/src/lib.rs: atomic poll state', run: metadataError },
]
