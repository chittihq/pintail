import { until, type Context, type Scenario } from '../harness'
import { gtidContains } from '../policy'

/** GOAL.md:324 and pintail-cdc/src/lib.rs:4: all touched WALs precede the SQLite position. */
async function durability(ctx: Context, site: string, committed = false) {
  await ctx.stopChurn()
  await ctx.converge('before-fault')
  await ctx.stop()
  const before = ctx.durable('before-cdc-fault').checkpoints[0]
  const witness = await ctx.commitWitness()
  await ctx.startChurn()
  const first = ctx.commits
  await until('multi-table transactions accumulate during downtime', async () => ctx.commits >= first + 2)
  await ctx.start(site)
  await ctx.fired(site)
  const after = ctx.durable('after-cdc-fault').checkpoints[0]
  ctx.check('checkpoint:acknowledges-exact-witness-only-after-commit', gtidContains(after.gtid_set, witness) === committed, witness)
  if (committed) {
    ctx.check('checkpoint:advances-after-commit', after.gtid_set !== before.gtid_set, JSON.stringify({ before: before.gtid_set, after: after.gtid_set }))
  } else {
    ctx.check('checkpoint:previous-transaction-retained', after.gtid_set === before.gtid_set && after.binlog_pos === before.binlog_pos,
      JSON.stringify({ before: before.gtid_set, after: after.gtid_set }))
  }
  const subset = await ctx.rows(`SELECT GTID_SUBSET('${after.gtid_set}', @@GLOBAL.gtid_executed)`)
  ctx.check('checkpoint:belongs-to-source-history', String(subset[0][0]) === '1')
  await ctx.start()
}

export async function metadataError(ctx: Context) {
  // Arm after the initial copy: meta.before_commit also covers snapshot chunks.
  const known = new Set((await ctx.activity()).map(r => r.id))
  await ctx.restart('meta.before_commit=error')
  await ctx.fired('meta.before_commit', 'error')
  await until('metadata failure visible in sync history', async () => (await ctx.activity()).some(r => r.status === 'error' && /failpoint meta.before_commit/.test(r.error ?? '')))
  ctx.check('metadata:error-visible', true)
  const generation = ctx.restartCount
  await until('supervisor succeeds after metadata error', async () => (await ctx.activity()).some(r => !known.has(r.id) && r.status === 'completed' && r.kind === ctx.mode))
  ctx.check('metadata:retries-without-restart', ctx.alive && ctx.restartCount === generation)
}

/**
 * MySQL deletes the children of a cascade without a row event. Between the
 * parent's delete and the child's repair pass the mirror serves rows the
 * source no longer has, and it knows: the parent's key is queued.
 */
async function cascadeAwaitingRepair(ctx: Context) {
  await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16));
    CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NOT NULL, KEY(basket_id),
      CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE)`)
  await ctx.stopChurn()
  await ctx.converge('cascade-tables')
  interface Standing { caught_up: boolean; pending_repair_tables?: number; incomplete_tables: number }
  const swept = () => ctx.pollStates().find(s => s.table_name === 'basket_lines')?.last_reconcile_at
  const held = async (table: string, id: number) => (await ctx.replicaRows(`SELECT id FROM ${table} WHERE id=${id}`)).length === 1
  let witnesses = 0
  const wrong: string[] = []
  for (let id = 1; id <= 6 && !witnesses && !wrong.length; id++) {
    await ctx.sql(`INSERT INTO baskets VALUES(${id},'b'); INSERT INTO basket_lines VALUES(${id},${id})`)
    await until('lines mirrored', async () => await held('basket_lines', id))
    const before = swept()
    await until('a repair pass just ended', async () => swept() !== before)
    await ctx.sql(`DELETE FROM baskets WHERE id=${id}`)
    await until('parent delete applied', async () => !await held('baskets', id))
    // The cycle that applied the delete reports itself when it ends.
    while (await held('basket_lines', id)) {
      const { replication } = await ctx.status() as unknown as { replication: Standing }
      if (await held('basket_lines', id)) { witnesses++; if (replication.caught_up) wrong.push(JSON.stringify(replication)) }
      await Bun.sleep(50)
    }
  }
  ctx.check('cascade:stale-child-witnessed', witnesses > 0, `${witnesses} samples`)
  ctx.check('cascade:stale-child-is-not-caught-up', wrong.length === 0, `${wrong.length}/${witnesses}: ${wrong[0] ?? ''}`)
  await until('caught up once the repair has run', async () =>
    (await ctx.status() as unknown as { replication: Standing }).replication.caught_up)
  await ctx.startChurn()
}

/**
 * The process dies between saying that the children of a cascade are stale and
 * storing the parent's delete. The next one's first pass reads that entry
 * while the parent is still here; the replay then stores the delete.
 */
async function cascadeQueuedFirst(ctx: Context) {
  await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16));
    CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NOT NULL, KEY(basket_id),
      CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE);
    INSERT INTO baskets VALUES(1,'gone'),(2,'stays'); INSERT INTO basket_lines VALUES(1,1),(2,2)`)
  await ctx.stopChurn()
  await ctx.converge('cascade-tables')
  await ctx.restart('cdc.after_cascade_queue')
  await ctx.startChurn()
  await ctx.sql('DELETE FROM baskets WHERE id=1')
  await ctx.fired('cdc.after_cascade_queue')
  ctx.check('cascade:queued-before-stored', ctx.durable('queued').cascade_pending.length > 0)
  await ctx.stopChurn()
  await ctx.start()
  const lines = async () => (await ctx.replicaRows('SELECT id FROM basket_lines ORDER BY id')).map(row => Number(row[0])).join()
  await until('the child went with its parent', async () => await lines() === '2')
  await until('caught up', async () => (await ctx.status() as unknown as { replication: { caught_up: boolean } }).replication.caught_up)
  ctx.check('cascade:only-the-gone-child-went', await lines() === '2')
  await ctx.startChurn()
}

/**
 * A moment of a few milliseconds: the parent's delete can be read in the
 * mirror, and the checkpoint after it is not committed. The cycle is held
 * there for three seconds, and has to say that the child is stale.
 */
async function cascadeBeforeItIsQueued(ctx: Context) {
  await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16));
    CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NOT NULL, KEY(basket_id),
      CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE);
    INSERT INTO baskets VALUES(1,'b'); INSERT INTO basket_lines VALUES(1,1)`)
  await ctx.stopChurn()
  await ctx.converge('cascade-tables')
  const replication = async () => (await ctx.status() as unknown as { replication: { caught_up: boolean } }).replication
  const held = async (table: string) => (await ctx.replicaRows(`SELECT id FROM ${table} WHERE id=1`)).length === 1
  await ctx.restart('cdc.before_checkpoint_commit@*=pause')
  await until('caught up before the delete', async () => (await replication()).caught_up)
  await ctx.sql('DELETE FROM baskets WHERE id=1')
  await until('parent delete readable', async () => !await held('baskets'))
  let samples = 0
  const wrong: string[] = []
  const deadline = Date.now() + 2_000
  while (Date.now() < deadline) {
    const now = await replication()
    if (await held('basket_lines')) { samples++; if (now.caught_up) wrong.push(JSON.stringify(now)) }
    await Bun.sleep(50)
  }
  await ctx.restart()
  await ctx.startChurn()
  ctx.check('cascade:the-moment-was-seen', samples > 0, `${samples} samples`)
  ctx.check('cascade:not-caught-up-before-it-is-queued', wrong.length === 0, `${wrong.length}/${samples}: ${wrong[0] ?? ''}`)
}

/**
 * The source is asked once which character sets its tables are in, when the
 * stream is level. One that does not answer holds the stream for seconds, and
 * is left alone. What it says counts when the stream has come past it: a
 * conversion made while it was asked is still to be read, and is no finding.
 */
async function characterSetsAsked(ctx: Context) {
  const proxy = ctx.proxy!
  const question = /CHARACTER_SET_NAME IS NOT NULL/
  const table = (name: string) => `CREATE TABLE ${name}(id BIGINT PRIMARY KEY,body VARCHAR(20),kind ENUM('a','b')) CHARACTER SET latin1; INSERT INTO ${name} VALUES(1,'one','a');`
  await ctx.stopChurn()
  await ctx.sql(table('set_unseen') + table('set_late') + table('set_kept') + "CREATE TABLE set_label(id BIGINT PRIMARY KEY,kind ENUM('a','b')) CHARACTER SET latin1")
  await ctx.converge('tables')
  const arrives = async (id: number, within: number) => {
    await ctx.sql(`INSERT INTO set_kept VALUES(${id},'row','b')`)
    return until(`row ${id}`, async () => (await ctx.replicaRows(`SELECT id FROM set_kept WHERE id=${id}`)).length === 1, within).then(() => true, () => false)
  }
  proxy.holdOnQuery(question)
  await ctx.restart()
  await until('the source is asked', async () => !!proxy.heldQuery)
  const passed = await arrives(2, 45_000)
  proxy.holdOnQuery(question)
  const next = await arrives(3, 20_000)
  await Bun.sleep(12_000)
  ctx.check('charsets:no-answer-does-not-hold-the-stream', passed && next && !proxy.heldQuery, `${passed} ${next} ${proxy.heldQuery}`)

  await ctx.restart()
  await until('the source is asked again', async () => !!proxy.heldQuery)
  await ctx.sql(`SET sql_log_bin=0; ALTER TABLE set_unseen CONVERT TO CHARACTER SET utf8mb4; ALTER TABLE set_label CONVERT TO CHARACTER SET utf8mb4; SET sql_log_bin=1;
    ALTER TABLE set_late CONVERT TO CHARACTER SET utf8mb4`)
  const advised = async () => (await ctx.status()).tables.filter(table => (table as { resync_advised?: unknown }).resync_advised).map(table => table.name).join()
  const seen = new Set<string>()
  const watch = async (ms: number) => { for (const end = Date.now() + ms; Date.now() < end; await Bun.sleep(100)) seen.add(await advised()) }
  // The stream reads the conversion next, and is kept at it for a while.
  proxy.releaseQuery()
  proxy.holdOnQuery(/information_schema\.STATISTICS/)
  await until('the stream has come to the conversion', async () => !!proxy.heldQuery)
  await watch(4_000)
  ctx.check('charsets:nothing-while-a-conversion-is-still-read', [...seen].join() === '', JSON.stringify([...seen]))
  proxy.releaseQuery()
  await until('the finding', async () => { seen.add(await advised()); return seen.size > 1 }, 60_000)
  await ctx.sql("TRUNCATE TABLE set_unseen; INSERT INTO set_unseen VALUES(5,'five','a')")
  await until('the TRUNCATE is read', async () => (await ctx.replicaRows('SELECT id FROM set_unseen')).map(String).join() === '5')
  seen.delete('')
  await watch(8_000)
  ctx.check('charsets:only-what-the-stream-will-not-read-itself', [...seen].join(' ') === 'set_unseen', JSON.stringify([...seen]))
  // Everything is copied anew when the log is gone, and right however little the recorded schema changed by it.
  proxy.cut()
  await ctx.sql('SET sql_log_bin=0; ALTER TABLE set_unseen CONVERT TO CHARACTER SET latin1; SET sql_log_bin=1; INSERT INTO set_kept VALUES(4,\'cut\',\'a\'); FLUSH BINARY LOGS')
  const logs = await ctx.rows('SHOW BINARY LOGS')
  await ctx.source.root.query(`PURGE BINARY LOGS TO '${logs.at(-1)![0]}'`)
  proxy.restore()
  await until('everything is copied anew', async () => (await ctx.replicaRows('SELECT id FROM set_kept WHERE id=4')).length === 1, 120_000)
  // It is left out while the table is copied, and gone for good once the cycle that copied it has ended.
  await until('the advice is gone and stays so', async () => { seen.clear(); await watch(4_000); return [...seen].join() === '' }, 60_000)
  // In the log this time, so the stream records it.
  await ctx.sql('ALTER TABLE set_label CONVERT TO CHARACTER SET utf8mb4')
  await until('nothing is left to advise', async () => await advised() === '', 60_000)
  await ctx.startChurn()
}

export const cdcScenarios: Scenario[] = [
  { slug: 'cdc-character-sets-asked', area: 'cdc', proxy: true, promise: 'crates/pintail-api/src/stream_charsets.rs: a difference counts once the stream has read up to it', run: characterSetsAsked },
  { slug: 'cdc-cascade-queued-first', area: 'cdc', promise: 'crates/pintail-cdc/src/lib.rs: a stale child is queued before its parent goes', run: cascadeQueuedFirst },
  { slug: 'cdc-cascade-before-it-is-queued', area: 'cdc', promise: 'crates/pintail-api/src/outage.rs: caught up needs every repair done', run: cascadeBeforeItIsQueued },
  { slug: 'cdc-cascade-awaiting-repair', area: 'cdc', promise: 'crates/pintail-api/src/outage.rs: queued cascade repairs are outstanding', run: cascadeAwaitingRepair },
  ...['cdc.after_ingest', 'cdc.after_first_table_sync', 'cdc.before_checkpoint_commit', 'cdc.after_checkpoint_commit', 'store.wal.before_sync'].map(site => ({
    slug: site === 'store.wal.before_sync' ? 'cdc-wal-before-sync' : site.replaceAll('.', '-').replaceAll('_', '-'),
    area: 'cdc' as const, promise: 'crates/pintail-cdc/src/lib.rs: crate durability contract',
    run: (ctx: Context) => durability(ctx, site, site === 'cdc.after_checkpoint_commit'),
  })),
  { slug: 'cdc-meta-commit-error', area: 'cdc', promise: 'crates/pintail-cdc/src/lib.rs: checkpoint commit after WAL synchronization', run: metadataError },
]
