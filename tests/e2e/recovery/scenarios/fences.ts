import mysql from 'mysql2/promise'
import { operatorApi, retiredAsExpected, until, type Context, type Scenario } from '../harness'
import { seedStandard } from '../schema'
import { post } from './operator'
import { oneCopyForTheLog } from './purge'

/** crates/pintail-cdc/src/fence.rs: what a table's copy holds, whatever its name does and whenever the process dies. */
const pair = `CREATE TABLE bin_live(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO bin_live VALUES(1,'was live'),(2,'was live'),(3,'was live');
  CREATE TABLE bin_spare(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO bin_spare VALUES(1,'was spare'),(2,'was spare')`
const swap = 'RENAME TABLE bin_live TO bin_between, bin_spare TO bin_live, bin_between TO bin_spare'

/** Every table right, and no table of the mirror's own: a name given away inside a statement must not stay behind. A name in `retired` is expected retired, by name and reason, as the source no longer has it. */
async function settled(ctx: Context, label: string, retired: string[] = ctx.retired) {
  await ctx.stopChurn()
  await ctx.converge(label, retired)
  const source = (await ctx.rows(`SELECT table_name FROM information_schema.tables WHERE table_schema='${ctx.schema}' ORDER BY 1`)).map(r => String(r[0]))
  const tables = (await ctx.status()).tables
  for (const name of retired) ctx.check(`tables:retired:${name}:${label}`, retiredAsExpected(tables, name), JSON.stringify(tables.find(t => t.name === name)))
  const mirror = tables.map(t => t.name).filter(name => !retired.includes(name)).sort()
  ctx.check(`tables:only-the-sources:${label}`, JSON.stringify(source.sort()) === JSON.stringify(mirror), mirror.join(','))
  await ctx.startChurn()
}
async function swapInterrupted(ctx: Context, site: string) {
  await ctx.restart(site)
  await ctx.sql(swap)
  await ctx.fired(site.split('@')[0])
  await ctx.start()
  // Refused until it is whole, or right: never an answer without the rows.
  const empty: string[] = []
  const swapped = async (table: string, value: string) => {
    const rows = await ctx.replicaRows(`SELECT value FROM ${table}`).catch(() => undefined)
    if (rows && !rows.length) empty.push(table)
    return !!rows?.length && rows.every(row => row[0] === value)
  }
  await until('both tables answer as the source', async () =>
    [await swapped('bin_live', 'was spare'), await swapped('bin_spare', 'was live')].every(Boolean))
  ctx.check('swap:no-table-answers-empty', empty.length === 0, `${empty.length}: ${empty[0] ?? ''}`)
  await settled(ctx, 'after-the-swap')
}
/** A new keyless table: a row applied twice, or passed over, never comes right by itself. */
async function newTableInterrupted(ctx: Context, site: string) {
  await ctx.restart(site)
  await ctx.sql("CREATE TABLE loose(kind VARCHAR(32),payload VARCHAR(64)); INSERT INTO loose VALUES('one','a'),('two','b'),('three','c')")
  await ctx.fired(site.split('@')[0])
  await ctx.sql("DELETE FROM loose WHERE kind='one'; UPDATE loose SET payload='changed' WHERE kind='two'; INSERT INTO loose VALUES('four','d'),('five','e')")
  await ctx.start()
  await settled(ctx, 'after-the-copy')
}
/** More rows than one chunk holds. */
const manyRows = (table: string) => `CREATE TABLE ${table}(id BIGINT PRIMARY KEY,value VARCHAR(32));
    INSERT INTO ${table} WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d WHERE n<9)
    SELECT 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n,'original'
    FROM d a CROSS JOIN d b CROSS JOIN d c CROSS JOIN d e CROSS JOIN d f CROSS JOIN d g
    WHERE 1+a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n <= 120000`
/** An operator's action takes the slot from a cycle whose copy of a new table has a chunk stored and waits for the next. No restart follows. A resync stores a probe that lists the new table, so its half would be followed; a backup, here refused for want of a bucket, stores none, so its CREATE is read as if for the first time. */
async function newTableCancelled(ctx: Context, action: 'resync' | 'backup') {
  const proxy = ctx.proxy!
  proxy.holdOnQuery(/FROM .*`fresh` WHERE/)
  await ctx.sql(manyRows('fresh'))
  await until('the first chunk is stored and the second asked for', async () => !!proxy.heldQuery)
  await ctx.sql("UPDATE fresh SET value='changed' WHERE id=5; DELETE FROM fresh WHERE id=6")
  if (action === 'resync') await post(ctx, '/tables/ledger/resync')
  else {
    const refused = await operatorApi(ctx, `${ctx.path}/backups`, { method: 'POST', body: {} }).then(() => '', String)
    ctx.check('backup:refused-after-it-took-the-slot', /HTTP 4\d\d/.test(refused) && !/another|running/.test(refused), refused)
  }
  await until('the copy was made again', async () => ctx.logLines(/snapshot table start .*table=fresh /).length > 1)
  const starts = ctx.logLines(/snapshot table start .*table=fresh /)
  ctx.check('copy:starts-from-nothing', starts.every(line => / completed_chunks=0 /.test(line)), starts.at(-1))
  await settled(ctx, 'after-the-copy')
}
async function alteredBeforeTheLock(ctx: Context) {
  const proxy = ctx.proxy!
  proxy.holdOnQuery(/^FLUSH TABLES WITH READ LOCK/)
  // Refused in place, so the table is copied again.
  await ctx.sql('ALTER TABLE graded DROP PRIMARY KEY, ADD PRIMARY KEY(id,slot)')
  await until('the recopy asks for its lock', async () => !!proxy.heldQuery)
  await ctx.sql("ALTER TABLE graded MODIFY grade ENUM('z','p','q') NOT NULL; ALTER TABLE graded MODIFY b INT AFTER slot")
  proxy.releaseQuery()
  await ctx.sql("INSERT INTO graded(id,slot,grade,a,b) VALUES(50,1,'p',10,20),(51,1,'q',30,40)")
  await settled(ctx, 'after-the-recopy')
  await ctx.diagnostic(/the table changed after it was probed for this copy/)
}
/** A new table is altered at once, before the copy that takes it in has its lock. */
async function newTableAlteredBeforeTheLock(ctx: Context) {
  const proxy = ctx.proxy!
  proxy.holdOnQuery(/^FLUSH TABLES WITH READ LOCK/)
  await ctx.sql("CREATE TABLE fresh(id BIGINT PRIMARY KEY,note VARCHAR(32)); INSERT INTO fresh VALUES(1,'short')")
  await until('the first copy asks for its lock', async () => !!proxy.heldQuery)
  await ctx.sql('ALTER TABLE fresh MODIFY note VARCHAR(64)')
  proxy.releaseQuery()
  await ctx.sql(`INSERT INTO fresh VALUES(2,'${'x'.repeat(60)}')`)
  await settled(ctx, 'after-the-copy')
  await ctx.diagnostic(/the table changed after it was probed for this copy/)
}
/** A new table gives its name away while its copy, its position taken, has yet to read it. The rename is read in the cycle that made the copy. */
async function newTableSwappedBeforeTheLock(ctx: Context) {
  const proxy = ctx.proxy!
  // Made in one second, so that only the stream can tell them apart.
  proxy.holdOnQuery(/SELECT 1 FROM .*`fresh` LIMIT 0/)
  await ctx.sql(`SET TIMESTAMP = 1700000000; CREATE TABLE fresh(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO fresh VALUES(1,'was first'),(2,'was first');
    CREATE TABLE fresh_new(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO fresh_new VALUES(1,'was next'),(2,'was next'),(3,'was next'); SET TIMESTAMP = DEFAULT`)
  await until('the copy has its position and asks for the table', async () => !!proxy.heldQuery)
  await ctx.sql('RENAME TABLE fresh TO fresh_old, fresh_new TO fresh')
  proxy.releaseQuery()
  await settled(ctx, 'after-the-copy')
}
/** A first copy dies with a chunk stored, and the table's name is another's before the next start. Nothing else happens at the source. */
async function firstCopySwappedWhileDown(ctx: Context, form: 'database' | 'new-table') {
  const proxy = ctx.proxy!
  await ctx.stopChurn()
  await ctx.sql(`CREATE TABLE fresh_new(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO fresh_new VALUES(1,'was next')`)
  if (form === 'database') await ctx.sql(manyRows('fresh'))
  await ctx.converge('before-the-copy')
  proxy.holdOnQuery(/FROM .*`fresh` WHERE/)
  if (form === 'database') await operatorApi(ctx, `${ctx.path}/snapshot`, { method: 'POST', body: { force: true } })
  else await ctx.sql(manyRows('fresh'))
  await until('the first chunk is stored and the second asked for', async () => !!proxy.heldQuery)
  await ctx.stop()
  proxy.releaseQuery()
  await ctx.sql('RENAME TABLE fresh TO fresh_old, fresh_new TO fresh')
  await ctx.start()
  // The full copy taken up again probes first and retires fresh_new, which
  // the source no longer has. The new table's form has no such row: there the
  // stream follows fresh_new's rename to fresh, so the list check holds it.
  // Held to it by every convergence after this one as well.
  ctx.retired = form === 'database' ? ['fresh_new'] : []
  await settled(ctx, 'after-the-copy')
  const starts = ctx.logLines(/snapshot table start /)
  ctx.check('copy:starts-from-nothing', starts.length > 0 && starts.every(line => / completed_chunks=0 /.test(line)), starts.at(-1))
}
async function rotatedWhileDown(ctx: Context) {
  await ctx.stop()
  const generation = (n: number) => `CREATE TABLE trail(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO trail VALUES(${n},'generation ${n}'),(${n + 10},'generation ${n}')`
  await ctx.sql(`${generation(1)}; RENAME TABLE trail TO trail_1; ${generation(2)}; RENAME TABLE trail_1 TO trail_2, trail TO trail_1; ${generation(3)}; ${swap}`)
  await ctx.start()
  await settled(ctx, 'after-the-rotation')
}
/** A quiet table included mid-stream, then a source whose logs start over: a failover, or a restore. */
async function quietAcrossRenumbering(ctx: Context) {
  await ctx.sql("FLUSH BINARY LOGS; FLUSH BINARY LOGS; CREATE TABLE quiet(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO quiet VALUES(1,'before')")
  await ctx.stopChurn()
  await ctx.converge('before-renumber')
  await ctx.stop()
  const executed = String((await ctx.rows('SELECT @@GLOBAL.gtid_executed'))[0][0])
  await ctx.sql(`RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = ${mysql.escape(executed)}`)
  await ctx.sql("TRUNCATE TABLE quiet; INSERT INTO quiet VALUES(2,'after'); ALTER TABLE quiet ADD COLUMN note VARCHAR(8) DEFAULT 'n'")
  await ctx.startChurn()
  await ctx.start()
  await settled(ctx, 'after-renumber')
  oneCopyForTheLog(ctx)
}

/** The stream stands before a TRUNCATE and the rows after it, the copy behind them, and the same process goes on. */
async function truncatedBeforeTheCopy(ctx: Context, form: 'resync' | 'partial-snapshot') {
  const truncated = `TRUNCATE TABLE refilled; INSERT INTO refilled VALUES ${Array.from({ length: 100 }, (_, i) => `(${1000 + i},'after')`).join(',')}`
  const generation = ctx.restartCount
  // The copy waits for the lock before it captures its position, and holds
  // the slot meanwhile: no cycle reads what is written under it.
  await ctx.sql('LOCK TABLES refilled WRITE')
  await post(ctx, '/tables/refilled/resync')
  if (form === 'partial-snapshot') {
    // That copy gives up on the lock and leaves the table owed; so does each
    // repair of it, until the snapshot has the slot.
    await until('the copy gave up', async () => ctx.logLines(/snapshot table (failed|deferred) .*table=refilled /).length > 0)
    const known = ctx.events.length
    await until('a partial snapshot has the slot', async () => {
      await operatorApi(ctx, `${ctx.path}/snapshot`, { method: 'POST', body: { force: false } }).catch(() => {})
      return ctx.events.slice(known).some(event => /snapshot\.partial_copy/.test(event))
    })
  }
  await ctx.sql(`${truncated}; UNLOCK TABLES`)
  await settled(ctx, 'after-the-truncate')
  ctx.check('refilled:every-row', (await ctx.replicaRows('SELECT id FROM refilled')).length === 100)
  ctx.check('refilled:same-process', ctx.alive && ctx.restartCount === generation)
  if (form === 'partial-snapshot') ctx.check('refilled:by-a-partial-snapshot', ctx.events.some(event => /snapshot\.partial_copy/.test(event)))
}

/** The copy a new table owes begins at the statement that gives it its name: filled under another one while the mirror was down. */
async function stagedTableCancelled(ctx: Context) {
  const proxy = ctx.proxy!
  await ctx.stop()
  await ctx.sql(`${manyRows('stage')}; RENAME TABLE stage TO fresh`)
  proxy.holdOnQuery(/FROM .*`fresh` WHERE/)
  await ctx.start()
  await until('the first chunk is stored and the second asked for', async () => !!proxy.heldQuery)
  await ctx.sql("UPDATE fresh SET value='changed' WHERE id=5; DELETE FROM fresh WHERE id=6")
  await post(ctx, '/tables/ledger/resync')
  await settled(ctx, 'after-the-copy')
}

const seeded = (sql: string) => async (ctx: Context) => { await seedStandard(ctx); await ctx.sql(sql) }
export const fenceScenarios: Scenario[] = [
  ...['cdc.rename.after_metadata@1', 'cdc.rename.after_metadata@2', 'cdc.rename.after_metadata@3', 'cdc.rename.after_directory@1', 'cdc.rename.after_directory@2', 'cdc.ddl.before_checkpoint'].map(site => ({
    slug: `rename-swap-${site.replace('cdc.', '').replaceAll(/[._@]/g, '-')}`, area: 'schema' as const, seed: seeded(pair),
    promise: 'crates/pintail-cdc/src/lib.rs: a rename read twice is applied once', run: (ctx: Context) => swapInterrupted(ctx, site),
  })),
  ...['snapshot.chunk.after_ingest', 'snapshot.table.before_complete', 'cdc.create.after_copy', 'cdc.ddl.before_checkpoint'].map(site => ({
    slug: `new-table-${site.replaceAll(/[._]/g, '-')}`, area: 'schema' as const,
    promise: 'crates/pintail-cdc/src/lib.rs: a new table is whole only behind its fence, and never goes on from an earlier copy', run: (ctx: Context) => newTableInterrupted(ctx, site),
  })),
  ...(['resync', 'backup'] as const).map(action => ({ slug: `new-table-copy-cancelled-by-${action}`, area: 'operator' as const, proxy: true,
    promise: 'crates/pintail-cdc/src/lib.rs: a new table never goes on from an earlier copy', run: (ctx: Context) => newTableCancelled(ctx, action) })),
  { slug: 'staged-table-copy-cancelled', area: 'operator', proxy: true, promise: 'crates/pintail-cdc/src/lib.rs: a table is whole only when its own copy ended', run: stagedTableCancelled },
  ...(['resync', 'partial-snapshot'] as const).map(form => ({ slug: `truncated-before-a-${form}`, area: 'operator' as const,
    promise: 'crates/pintail-cdc/src/lib.rs: a statement the copy was made after is not applied to it',
    seed: seeded("CREATE TABLE refilled(id BIGINT PRIMARY KEY,value VARCHAR(32)); INSERT INTO refilled VALUES(1,'before'),(2,'before')"), run: (ctx: Context) => truncatedBeforeTheCopy(ctx, form) })),
  { slug: 'recopy-altered-before-its-lock', area: 'schema', proxy: true, promise: 'crates/pintail-snapshot/src/lib.rs: a copy is of the table that was probed',
    seed: seeded("CREATE TABLE graded(id BIGINT,slot INT,grade ENUM('p','q') NOT NULL,a INT,b INT,PRIMARY KEY(id)); INSERT INTO graded VALUES(1,1,'p',1,2),(2,1,'q',3,4)"), run: alteredBeforeTheLock },
  { slug: 'new-table-altered-before-its-lock', area: 'schema', proxy: true, promise: 'crates/pintail-snapshot/src/lib.rs: a copy is of the table that was probed', run: newTableAlteredBeforeTheLock },
  { slug: 'new-table-swapped-before-its-lock', area: 'schema', proxy: true, promise: 'crates/pintail-snapshot/src/lib.rs: a name read late is another table when the stream finds its rename', run: newTableSwappedBeforeTheLock },
  ...(['database', 'new-table'] as const).map(form => ({ slug: `first-copy-of-a-${form}-swapped-while-down`, area: form === 'database' ? 'operator' as const : 'schema' as const, proxy: true,
    promise: 'crates/pintail-snapshot/src/lib.rs: a copy taken up again does not mix two tables', run: (ctx: Context) => firstCopySwappedWhileDown(ctx, form) })),
  { slug: 'names-rotated-while-down', area: 'schema', seed: seeded(pair), promise: 'crates/pintail-cdc/src/fence.rs: a copy belongs to a name, and holds what the source did to that name', run: rotatedWhileDown },
  { slug: 'renumbered-binlogs-quiet-table', area: 'purge', promise: 'crates/pintail-cdc/src/fence.rs: a fence goes once the checkpoint has passed it', run: quietAcrossRenumbering },
]
