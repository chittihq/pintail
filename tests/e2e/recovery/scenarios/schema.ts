import { until, type Context, type Scenario } from '../harness'
import { exactDiff } from '../policy'
import { seedStandard } from '../schema'
import { Subject, withSubject } from '../subject'
import { purgeWhileDown, partialIsNotHealthy } from './purge'
import { fenceScenarios } from './fences'

export async function seedBig(ctx: Context) {
  await seedStandard(ctx)
  await ctx.sql(`CREATE TABLE big(id BIGINT PRIMARY KEY,value VARCHAR(32));
    INSERT INTO big WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d WHERE n<9)
    SELECT 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n,'original'
    FROM d a CROSS JOIN d b CROSS JOIN d c CROSS JOIN d e CROSS JOIN d f CROSS JOIN d g
    WHERE 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n <= 300000`)
}
async function interruptedRepair(ctx: Context, mutation: string) {
  await purgeWhileDown(ctx)
  // With one worker the small accounts/audit tables finish first; the
  // third durable chunk is big's first page, before its journal commit.
  await ctx.start('snapshot.chunk.after_ingest@3')
  await ctx.fired('snapshot.chunk.after_ingest')
  partialIsNotHealthy(ctx, 'schema-window')
  await ctx.sql(mutation)
  await ctx.start()
}
/**
 * A server that tells case apart has two tables in `Report` and `report`. The
 * mirrored one is dropped after the other was made: that one is a table of its
 * own. It is copied under its own name, and the one that is gone stays gone.
 */
async function inOtherLetters(ctx: Context) {
  const setting = String((await ctx.rows('SELECT @@lower_case_table_names'))[0]?.[0])
  ctx.check('letters:the-source-tells-them-apart', setting === '0', setting)
  await ctx.sql(`CREATE TABLE Report(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO Report VALUES(1,'first'),(2,'first')`)
  await ctx.converge('the first is followed')
  await ctx.stopChurn()
  await ctx.sql(`CREATE TABLE report(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO report VALUES(1,'other'),(3,'other')`)
  await ctx.sql('DROP TABLE Report')
  // Followed as far as its DROP is read, and never again.
  const back = new Set<string>()
  let gone = false
  const follow = async (label: string) => {
    await until(label, async () => {
      const first = (await ctx.status()).tables.find(table => table.name === 'Report')
      if (!first || first.state === 'excluded') gone = true
      else if (gone) back.add(`Report is ${first.state}`)
      return !(await ctx.compareExact())
    }, 120_000)
  }
  await follow('the other is followed')
  await ctx.sql(`UPDATE report SET value='later' WHERE id=1; DELETE FROM report WHERE id=3; INSERT INTO report VALUES(4,'later')`)
  await follow('and goes on')
  await ctx.restart()
  await ctx.converge('after a restart')
  const rows = (await ctx.status()).tables.filter(table => table.name.toLowerCase() === 'report')
  ctx.check('letters:one-table-is-left', rows.length === 1 && rows[0].name === 'report' && rows[0].state === 'streaming', JSON.stringify(rows))
  ctx.check('letters:the-first-is-not-brought-back', gone && !back.size, [...back].join(', '))
  await ctx.startChurn()
}
/**
 * A key gets its columns in another order while the database is paused, and a
 * probe lists it so before the stream has read the statement. Every row is
 * changed on both sides of that: is each there once, as the source has it?
 */
async function keyReorderedAhead(ctx: Context) {
  const subject = new Subject(ctx, 'int', 'cdc')
  await withSubject(ctx, subject, async () => {
    await subject.seedWith(`CREATE TABLE k_pairs(tenant INT NOT NULL, item INT NOT NULL, body VARCHAR(40), UNIQUE KEY pair(tenant,item));
      INSERT INTO k_pairs WITH RECURSIVE i(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM i WHERE i<200) SELECT i DIV 50,i,'first' FROM i`)
    await subject.connectDatabase()
    await subject.ask('/snapshot', { force: false })
    await until('the first copy landed', async () => (await subject.status()).state === 'streaming', 60_000)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'paused' })
    await subject.sql(`UPDATE k_pairs SET body='before' WHERE item<20; ALTER TABLE k_pairs DROP INDEX pair, ADD UNIQUE KEY pair(item,tenant);
      UPDATE k_pairs SET body='after' WHERE item BETWEEN 100 AND 120; DELETE FROM k_pairs WHERE item>190`)
    await subject.api(`${subject.path}/probe`)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'cdc' })
    const all = 'SELECT tenant,item,body FROM k_pairs ORDER BY item,tenant,body'
    const differs = async () => exactDiff(await subject.rows(all), await subject.replicaRows(all))
    const exact = async (what: string) => {
      let last: unknown
      await until(what, async () => !(last = await differs().catch(error => String(error).slice(0, 200))), 60_000).catch(() => {})
      return last ? `${what}: ${last}` : ''
    }
    const wrong = [await exact('once the stream is past the statement')]
    await subject.sql("UPDATE k_pairs SET body='later' WHERE item<30; DELETE FROM k_pairs WHERE item BETWEEN 40 AND 45; INSERT INTO k_pairs VALUES(9,900,'new')")
    wrong.push(await exact('after further changes'))
    const { tables } = await subject.status()
    subject.notes.push(`the table reads ${tables.find(t => t.name === 'k_pairs')?.state}`)
    ctx.check('schema:a-reordered-key-doubles-no-row', !wrong.join(''), `${wrong.filter(Boolean).join(' || ')}; ${subject.notes.at(-1)}`)
  })
}

/** docs/limitations.md:369 and :373; DDL and polling: drift re-probe and generation replacement. */
export const schemaScenarios: Scenario[] = [
  { slug: 'repair-alter-add-column', area: 'schema', seed: seedBig, promise: 'docs/limitations.md: ADD COLUMN evolves schema', run: ctx => interruptedRepair(ctx,
    "ALTER TABLE big ADD COLUMN flag TINYINT NOT NULL DEFAULT 0; INSERT INTO big VALUES(400001,'new',1)") },
  { slug: 'repair-truncate', area: 'schema', seed: seedBig, promise: 'docs/limitations.md: TRUNCATE replaces generation', run: ctx => interruptedRepair(ctx,
    `TRUNCATE TABLE big; INSERT INTO big VALUES ${Array.from({length:100},(_,i)=>`(${400001+i},'replacement')`).join(',')}`) },
  { slug: 'repair-drop-recreate', area: 'schema', seed: seedBig, promise: 'docs/limitations.md: DROP and recreated table identity', run: ctx => interruptedRepair(ctx,
    "DROP TABLE big; CREATE TABLE big(id BIGINT PRIMARY KEY,value VARCHAR(32),new_flag BIGINT DEFAULT NULL); INSERT INTO big VALUES(400001,'replacement',7),(400002,'delete-later',8)") },
  { slug: 'repair-rename', area: 'schema', seed: seedBig, promise: 'docs/limitations.md: a name renamed away mid-copy is retained as a dropped table', run: async ctx => {
    await interruptedRepair(ctx, 'RENAME TABLE big TO big2')
    ctx.gap = {table:'big',pattern:/^excluded$/,promise:'docs/limitations.md: the old name of a table renamed mid-copy is retained as a dropped table, never streamed or served'}
  } },
  { slug: 'dropped-beside-other-letters', area: 'schema', promise: 'crates/pintail-types/src/names.rs: two names in other letters are two tables where the source says so', run: inOtherLetters },
  { slug: 'reconcile-alter', area: 'schema', mode: 'polling', seed: seedBig, promise: 'docs/limitations.md: polling re-probe after DDL', run: async ctx => {
    const previous = ctx.pollStates().find(t => t.table_name === 'big')?.last_reconcile_at
    await until('scheduled reconciliation reaches large table', async () => ctx.pollStates().find(t => t.table_name === 'big')?.last_reconcile_at !== previous)
    // Interrupt between page ingestion and metadata, then change the
    // schema before retry: deterministic overlap with the failed cycle.
    await ctx.restart('poll.reconcile.before_state_commit@3')
    await ctx.fired('poll.reconcile.before_state_commit')
    await ctx.sql('ALTER TABLE big ADD COLUMN flag TINYINT NOT NULL DEFAULT 0')
    await ctx.start()
  } },
  { slug: 'key-reordered-under-a-probe', area: 'operator', promise: 'crates/pintail-store/src/store/key_order.rs: a table is followed by the key its rows are stored under', run: keyReorderedAhead },
  ...fenceScenarios,
]
