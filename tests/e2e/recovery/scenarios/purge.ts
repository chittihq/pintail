import mysql from 'mysql2/promise'
import { until, type Context, type Scenario } from '../harness'

/** docs/limitations.md:327 and supervisor.rs:48: CDC purge recovery: once per invocation, from a fresh source snapshot. */
export async function purgeWhileDown(ctx: Context) {
  await ctx.stop()
  const old = ctx.durable('before-purge').checkpoints[0]
  const before = ctx.commits
  await until('committed writes beyond captured position', async () => ctx.commits >= before + 10)
  await ctx.sql('FLUSH BINARY LOGS; FLUSH BINARY LOGS')
  const file = String((await ctx.rows('SHOW BINARY LOG STATUS'))[0][0])
  await ctx.sql(`PURGE BINARY LOGS TO '${file}'`)
  const retained = await ctx.rows('SHOW BINARY LOGS')
  ctx.check('purge:required-file-is-gone', !retained.some(row => row[0] === old.binlog_file))
}
export function partialIsNotHealthy(ctx: Context, label: string, scope: 'database' | 'table' = 'database') {
  const state = ctx.durable(label)
  const incomplete = new Set(state.snapshot_chunks.filter(c => c.status !== 'completed').map(c => c.table_name))
  for (const table of state.tables) if (!table.copy_complete) incomplete.add(table.name)
  ctx.check(`partial-copy:not-healthy:${label}`, state.tables.every(t => !incomplete.has(t.name) || !['streaming','polling'].includes(t.state)))
  // A one-table repair leaves the database live for its other tables.
  if (incomplete.size && scope === 'database') ctx.check(`partial-database:not-healthy:${label}`, !['streaming','polling'].includes(state.databases[0]?.state))
}
async function recover(ctx: Context, faults: string[]) {
  await purgeWhileDown(ctx)
  for (const [index, fault] of faults.entries()) {
    await ctx.start(fault)
    if (index === 0) await ctx.diagnostic(/cdc\.resnapshot .*unavailable source position/)
    await ctx.fired(fault.split('@')[0])
    partialIsNotHealthy(ctx, `after-${fault.replaceAll('@', '-')}`)
  }
  await ctx.start()
  if (!faults.length) await ctx.diagnostic(/cdc\.resnapshot .*unavailable source position/)
  await until('purge recovery returns to streaming', async () => (await ctx.status()).state === 'streaming')
}
/** What was planned for the children of a cascade before the recovery is about rows it replaced. */
async function plannedBeforePurge(ctx: Context) {
  await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16)); INSERT INTO baskets VALUES(1,'a'),(2,'b');
    CREATE TABLE basket_notes(basket_id BIGINT NOT NULL, body VARCHAR(16), KEY(basket_id),
      CONSTRAINT note_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE); INSERT INTO basket_notes VALUES(1,'x'),(2,'y')`)
  await until('mirrored', async () => (await ctx.replicaRows('SELECT body FROM basket_notes').catch(() => [])).length === 2)
  await purgeWhileDown(ctx)
  await ctx.start()
  await ctx.diagnostic(/cdc\.resnapshot .*unavailable source position/)
  await until('purge recovery returns to streaming', async () => (await ctx.status()).state === 'streaming')
  // Past two intervals of the cascade pass.
  await Bun.sleep(12_000)
  ctx.noDiagnostic(/table=basket_notes.*(a foreign-key action|is being recopied)/)
}
/** A source rebuilt by an upgrade or a restore renumbers its binlogs but keeps every transaction; the GTID set alone says where to resume. */
/**
 * The history is kept, and a log that was started over cannot show whether a
 * transaction without a GTID came after the place: one copy, for that reason.
 */
export function oneCopyForTheLog(ctx: Context) {
  const taken = ctx.logLines(/cdc\.resnapshot db=/)
  ctx.check('renumber:one-copy-for-the-log-alone', taken.length === 1 && /where this mirror stands at \d+, is gone, and the source goes on in/.test(taken[0]), taken.join(' || '))
}

async function renumberedBinlogs(ctx: Context) {
  await ctx.sql('FLUSH BINARY LOGS; FLUSH BINARY LOGS')
  const before = ctx.commits
  await until('the stream checkpoints past the flushed files', async () => ctx.commits >= before + 20)
  // Caught up first, as a source taken down for an upgrade leaves it: a
  // transaction the stream had not read when the old files went is truly
  // lost, and 1236 is then the right answer.
  await ctx.stopChurn()
  await ctx.converge('before-renumber')
  // The rows can be read a moment before the position that covers them is
  // committed. Killed in between, the mirror would lack what it has.
  await until('the position covers the rows', async () =>
    String((await ctx.rows(`SELECT GTID_SUBSET(@@GLOBAL.gtid_executed,${mysql.escape(ctx.committedGtids())})`))[0][0]) === '1')
  await ctx.stop()
  const old = ctx.durable('before-renumber').checkpoints[0]
  const executed = String((await ctx.rows('SELECT @@GLOBAL.gtid_executed'))[0][0])
  await ctx.sql(`RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = ${mysql.escape(executed)}`)
  const retained = (await ctx.rows('SHOW BINARY LOGS')).map(row => String(row[0]))
  ctx.check('renumber:checkpoint-file-is-gone', !retained.includes(old.binlog_file), `${old.binlog_file} -> ${retained.join(',')}`)
  const history = String((await ctx.rows('SELECT @@GLOBAL.gtid_executed'))[0][0])
  ctx.check('renumber:history-is-kept', history === executed, history)
  await ctx.startChurn()
  await ctx.start()
  const resumed = ctx.commits
  await until('writes after the renumbering', async () => ctx.commits >= resumed + 20)
  await ctx.stopChurn()
  await ctx.converge('after-renumber')
  oneCopyForTheLog(ctx)
  await ctx.startChurn()
}
/**
 * A source that holds everything the mirror has goes on under a new server
 * identity, which numbers from one. Its change must not lose to the stored
 * row, whose transaction had a higher number, and nothing is copied for it.
 */
async function newIdentity(ctx: Context) {
  const rebuilt = 'e1d2c3b4-a5f6-4789-8abc-0000000009a1'
  const owner = async (id: number) => (await ctx.replicaRows(`SELECT owner FROM accounts WHERE id = ${id}`))[0]?.[0]
  const notes = async () => (await ctx.replicaRows(`SELECT payload FROM audit WHERE kind = 'identity' ORDER BY payload`)).join()
  const as = (number: number, statement: string) => ctx.sql(`SET gtid_next = '${rebuilt}:${number}'; START TRANSACTION; ${statement}; COMMIT; SET gtid_next = 'AUTOMATIC'`)
  await ctx.stopChurn()
  // Stored by the stream first, and so under numbers far above the new server's.
  await ctx.sql(`UPDATE accounts SET owner = 'before' WHERE id = 2; INSERT INTO accounts VALUES (3, 'before', 1, NOW(6)); INSERT INTO audit VALUES ('identity', '1 before')`)
  await until('the rows are stored', async () => await owner(2) === 'before' && await owner(3) === 'before' && await notes() === '1 before')
  await as(1, `UPDATE accounts SET owner = 'new-identity' WHERE id = 2`)
  await until('the change is applied', async () => await owner(2) === 'new-identity', 30_000)
  await as(2, 'DELETE FROM accounts WHERE id = 3')
  await until('the row is gone', async () => await owner(3) === undefined, 30_000)
  await as(3, `INSERT INTO audit VALUES ('identity', '2 new-identity'), ('identity', '2 new-identity')`)
  await until('a table without a key has its rows', async () => await notes() === '1 before,2 new-identity,2 new-identity', 30_000)
  await ctx.sql(`UPDATE accounts SET owner = 'after' WHERE id = 2; INSERT INTO accounts VALUES (3, 'after', 1, NOW(6)); INSERT INTO audit VALUES ('identity', '3 after')`)
  await until('and the ones after them', async () => await owner(2) === 'after' && await owner(3) === 'after' && await notes() === '1 before,2 new-identity,2 new-identity,3 after', 30_000)
  // The log starts over with the process.
  const copies = ctx.logLines(/cdc\.resnapshot db=/)
  await ctx.restart()
  await ctx.converge('after a restart')
  copies.push(...ctx.logLines(/cdc\.resnapshot db=/))
  ctx.check('identity:nothing-is-copied', !copies.length, copies.join(' | '))
  await ctx.startChurn()
}
/**
 * A table made again with its key columns in another order, in the part of the
 * log that was purged. A store opens under either order; under the wrong one an
 * update adds a second row and a delete misses its own.
 */
async function keyReorderedInPurgedLog(ctx: Context) {
  await ctx.sql(`CREATE TABLE parts(tenant INT, id INT, v INT, PRIMARY KEY(tenant,id)); INSERT INTO parts VALUES(1,7,1)`)
  await until('mirrored', async () => (await ctx.replicaRows('SELECT v FROM parts').catch(() => [])).length === 1)
  await ctx.stop()
  await ctx.sql(`DROP TABLE parts; CREATE TABLE parts(tenant INT, id INT, v INT, PRIMARY KEY(id,tenant)); INSERT INTO parts VALUES(1,100,5),(1,200,5),(2,100,5)`)
  await purgeWhileDown(ctx)
  await ctx.start()
  await ctx.diagnostic(/cdc\.resnapshot .*unavailable source position/)
  const rows = async () => (await ctx.replicaRows('SELECT tenant,id,v FROM parts ORDER BY id,tenant').catch(() => [])).map(row => row.join(' ')).join()
  await until('its new rows are copied', async () => await rows() === '1 100 5,2 100 5,1 200 5' && (await ctx.status()).state === 'streaming')
  // By another cycle than the one that copied it.
  await Bun.sleep(3_000)
  await ctx.sql('UPDATE parts SET v=6 WHERE id=100; DELETE FROM parts WHERE id=200')
  await ctx.stopChurn()
  await ctx.converge('after the changes')
  ctx.check('purge:key-reordered:rows', await rows() === '1 100 6,2 100 6', await rows())
  await ctx.startChurn()
}
export const purgeScenarios: Scenario[] = [
  { slug: 'purge-key-reordered', area: 'purge', promise: 'docs/limitations.md: a table made again with another key in the purged log', run: keyReorderedInPurgedLog },
  { slug: 'renumbered-binlogs-resume', area: 'purge', promise: 'crates/pintail-cdc/src/lib.rs: a GTID resume names no file', run: renumberedBinlogs },
  { slug: 'new-source-identity-goes-on', area: 'purge', promise: 'crates/pintail-cdc/src/lib.rs: a transaction versions above every stored row', run: newIdentity },
  { slug: 'purge-cascade-planned-before', area: 'purge', promise: 'crates/pintail-api/src/supervisor.rs: a cascade plan does not outlive the copies of a purge recovery', run: plannedBeforePurge },
  { slug: 'purge-auto-resnapshot', area: 'purge', promise: 'docs/limitations.md: automatic purge recovery', run: ctx => recover(ctx, []) },
  { slug: 'purge-resnapshot-abort-once', area: 'purge', promise: 'crates/pintail-api/src/supervisor.rs: interrupted copy recovery', run: ctx => recover(ctx, ['snapshot.chunk.after_ingest@2']) },
  { slug: 'purge-resnapshot-abort-twice', area: 'purge', promise: 'docs/limitations.md: purge recovery once per runner invocation', run: ctx => recover(ctx, ['snapshot.chunk.after_ingest@2', 'snapshot.table.before_complete']) },
  { slug: 'purge-resnapshot-position-abort', area: 'purge', promise: 'crates/pintail-cdc/src/lib.rs: durable resnapshot handoff', run: ctx => recover(ctx, ['cdc.resnapshot.after_targets']) },
]
