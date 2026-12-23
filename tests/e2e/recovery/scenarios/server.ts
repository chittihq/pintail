import { docker } from '../../lib'
import { Source, until, type Context, type Scenario } from '../harness'
import { Subject, withSubject, type Run } from '../subject'

const promise = 'crates/pintail-cdc/src/lineage.rs: another server behind the same database is followed if it holds the same data, and copied if it does not'

/** Binary logs without the names of transactions: a position is one server's own. */
const byFile = ['--gtid-mode=OFF', '--enforce-gtid-consistency=OFF']
const keyless = (origin: string) => `CREATE TABLE k_notes(n INT, body VARCHAR(16)); INSERT INTO k_notes VALUES(1,'${origin}'),(2,'${origin}'),(2,'${origin}');`
/**
 * New rows, and changes of ones stored long before: those lose to the stored
 * row if they are numbered below it. Nothing is deleted from the table without
 * a key: it would be copied for that on any server.
 */
const round = (n: number) => `INSERT INTO a_side VALUES(${7000 + n},${n},'round ${n}'); UPDATE a_side SET body='round ${n}',seq=${n} WHERE id IN (3,4); DELETE FROM a_side WHERE id=${10 + n};
  UPDATE m_subject SET body='round ${n}',seq=${n} WHERE id IN (17,120017); DELETE FROM m_subject WHERE id=${50 + n};
  INSERT INTO k_notes VALUES(${n},'round ${n}')`

async function statement(source: Source, sql: string) { await source.root.query({ sql, timeout: 60_000 }) }
async function value(source: Source, sql: string) {
  const [rows] = await source.root.query({ sql, rowsAsArray: true, timeout: 60_000 })
  return String((rows as unknown[][])[0]?.[0])
}
/** Makes `replica` follow `primary` by the names of transactions. It keeps those of its own, as one that was set up by hand does. */
async function replicate(primary: Source, replica: Source, fresh: boolean) {
  const host = (await docker('inspect', '--format', '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}', primary.name)).stdout.trim()
  if (fresh) await statement(replica, "SET sql_log_bin=0; DROP USER 'pintail'@'%'; SET sql_log_bin=1")
  await statement(replica, `CHANGE REPLICATION SOURCE TO SOURCE_HOST='${host}',SOURCE_PORT=3306,SOURCE_USER='root',SOURCE_PASSWORD='pintail-root',SOURCE_AUTO_POSITION=1,GET_SOURCE_PUBLIC_KEY=1; START REPLICA`)
}
async function level(primary: Source, replica: Source) {
  const executed = (await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')
  const waited = await value(replica, `SELECT WAIT_FOR_EXECUTED_GTID_SET('${executed}',60)`)
  if (waited !== '0') throw new Error(`the replica did not catch up: ${waited}`)
}
const promote = (replica: Source) => statement(replica, 'STOP REPLICA; RESET REPLICA ALL')

async function exact(subject: Subject, label: string, timeout = 60_000) {
  const wrong = await subject.settle(label, timeout)
  return wrong.map(w => `${label}: ${w.table} expected ${w.expected}, found ${w.found} (${w.how}); ${w.reads}`)
}
/**
 * Tells whether anything was copied since it was called. A cycle that copies
 * everything says so in the log alone, which starts over with the process: ask
 * before each restart.
 */
async function copies(subject: Subject) {
  const known = new Set((await subject.activity()).map(r => r.id))
  return async () => {
    const runs = (await subject.activity()).filter(r => !known.has(r.id) && /snapshot/.test(r.kind)).map(r => `${r.kind} ${r.status}`)
    return [...runs, ...subject.ctx.logLines(/cdc\.resnapshot db=/)]
  }
}

/** A primary and its replica, both of the scenario's own, and a mirror that is level with the primary. */
async function pair(ctx: Context, body: (subject: Subject, primary: Source, replica: Source) => Promise<void>) {
  const primary = new Source(), replica = new Source(false, ['--server-id=954'])
  try {
    await Promise.all([primary.start(), replica.start()])
    const subject = new Subject(ctx, 'int', 'cdc', primary)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await replicate(primary, replica, true)
      await subject.land()
      // Many transactions, so that the numbers of the other server lie far below.
      for (let n = 0; n < 200; n++) await subject.sql(`INSERT INTO a_side VALUES(${8000 + n},${n},'before')`)
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      if (wrong.length) throw new Error(wrong.join())
      await body(subject, primary, replica)
    })
  } finally { await primary.close(); await replica.close() }
}
const pointAt = async (subject: Subject, source: Source) => { await subject.configure({ dsn: subject.directDsn(source) }); await subject.follow(source) }

/** To the replica and back again. Each server numbers its own transactions, and nothing is copied. */
const promoted = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  // What set the replica up, its accounts among it: the primary has its own, and cannot apply these later.
  const setUp = (await value(replica, `SELECT GTID_SUBTRACT(@@GLOBAL.gtid_executed,'${(await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')}')`)).replaceAll('\n', '')
  const copied = await copies(subject)
  await promote(replica)
  await pointAt(subject, replica)
  const wrong = await exact(subject, 'quiet-after-the-failover')
  await subject.sql(round(2))
  await subject.sql(`ALTER TABLE a_side ADD COLUMN extra INT DEFAULT 5; INSERT INTO a_side VALUES(7100,1,'extra',6); UPDATE a_side SET extra=7 WHERE id=5`)
  wrong.push(...await exact(subject, 'after-writes-on-the-other-server'))
  const early = await copied()
  ctx.check('server:a-failover-copies-nothing', !early.length, early.join(', '))
  await ctx.restart()
  await subject.sql(`UPDATE a_side SET extra=8 WHERE id=6; UPDATE a_side SET body='again',seq=99 WHERE id=3`)
  wrong.push(...await exact(subject, 'after-a-restart'))
  await statement(primary, `SET GLOBAL gtid_purged='+${setUp}'`)
  await replicate(replica, primary, false)
  await level(replica, primary)
  await promote(primary)
  await pointAt(subject, primary)
  await subject.sql("INSERT INTO a_side VALUES(7200,1,'back',1); UPDATE a_side SET body='back',seq=100 WHERE id IN (3,7100); DELETE FROM m_subject WHERE id=17; INSERT INTO k_notes VALUES(9,'back')")
  wrong.push(...await exact(subject, 'after-the-way-back'))
  const again = await copied()
  ctx.check('server:the-way-back-copies-nothing', !again.length, again.join(', '))
  ctx.check('server:a-failover-loses-nothing', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/** What the mirror serves, by a number that every row and change of `round` moves. */
const served = async (subject: Subject) => JSON.stringify(await subject.replicaRows('SELECT COUNT(*),SUM(seq),MAX(id) FROM a_side'))
/** Watches a mirror that has to stand still: what it claimed, served and said meanwhile. */
async function standsStill(subject: Subject, seconds: number) {
  const before = await served(subject)
  await until('it says that it waits', async () => Boolean((await subject.status()).replication.waiting_for_source), 30_000)
  const faults = new Set<string>()
  let message = ''
  const end = Date.now() + seconds * 1000
  while (Date.now() < end) {
    const { replication } = await subject.status()
    if (replication.caught_up) faults.add('claims to be caught up')
    if (!replication.waiting_for_source) faults.add('does not say that it waits')
    message = replication.waiting_for_source?.message ?? message
    const now = await served(subject)
    if (now !== before) faults.add(`served ${before}, then ${now}`)
    await Bun.sleep(500)
  }
  return { faults: [...faults], message }
}

/**
 * The mirror is ahead of the replica it is pointed at. The replica has a
 * transaction of its own and does not apply the primary's at the moment, for
 * longer than a server that is no replica is given. The mirror waits for it,
 * through a restart too, and copies nothing.
 */
const late = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  const wrong = await exact(subject, 'ahead-of-the-replica')
  await statement(replica, `USE ${subject.schema}; INSERT INTO a_side VALUES(9000,1,'its own')`)
  const copied = await copies(subject)
  await pointAt(subject, replica)
  const first = await standsStill(subject, 80)
  const early = await copied()
  await ctx.restart()
  const second = await standsStill(subject, 10)
  const refused = await subject.api(`${subject.path}/tables/a_side/resync`, 'POST').then(() => 'accepted', error => String(error))
  const third = await standsStill(subject, 5)
  await statement(replica, 'START REPLICA')
  await level(primary, replica)
  await promote(replica)
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'the-replica-has-caught-up'))
  const faults = [...first.faults, ...second.faults, ...third.faults]
  const again = [...early, ...await copied()]
  ctx.check('server:copies-no-table-from-a-late-replica', refused.includes('409') && refused.includes('has to wait'), refused)
  ctx.check('server:stands-still-behind-a-late-replica', !faults.length, faults.join(', '))
  ctx.check('server:says-why-since-when-and-what-to-do', /lacks \d+ transactions.*since \d{4}-.*copied again.*forced snapshot/.test(first.message), first.message)
  ctx.check('server:a-late-replica-copies-nothing', !again.length, again.join(', '))
  ctx.check('server:a-late-replica-loses-nothing', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * The replica has transactions of its own that change nothing mirrored, a
 * monitor's among them, made while the mirror reads from it. The primary
 * never gets them, and the mirror goes back to it all the same.
 */
const own = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  const copied = await copies(subject)
  await pointAt(subject, replica)
  const wrong = await exact(subject, 'on-the-replica')
  await statement(replica, "CREATE DATABASE monitor; CREATE TABLE monitor.beat(id INT PRIMARY KEY, n INT); INSERT INTO monitor.beat VALUES(1,0); CREATE USER 'reader'@'%'")
  for (let n = 0; n < 20; n++) await statement(replica, 'UPDATE monitor.beat SET n=n+1')
  await subject.follow(primary); await subject.sql(round(2)); await subject.follow(replica)
  await level(primary, replica)
  wrong.push(...await exact(subject, 'after-its-own'))
  await ctx.restart()
  await statement(replica, 'UPDATE monitor.beat SET n=n+1')
  wrong.push(...await exact(subject, 'after-its-own-and-a-restart'))
  const early = await copied()
  await pointAt(subject, primary)
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'back-at-the-primary', 45_000))
  const again = [...early, ...await copied()]
  ctx.check('server:a-replicas-own-transactions-copy-nothing', !again.length, again.join(', '))
  ctx.check('server:a-replicas-own-transactions-are-no-loss', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/** A server the mirror waits for, whose rows the operator wants now: a forced snapshot ends the wait at once. */
const ended = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  await exact(subject, 'ahead-of-the-replica')
  await pointAt(subject, replica)
  const { faults } = await standsStill(subject, 5)
  ctx.check('server:stands-still-until-told', !faults.length, faults.join(', '))
  const told = Date.now()
  await subject.ask('/snapshot', { force: true })
  const wrong = await exact(subject, 'after-the-forced-snapshot', 40_000)
  const { waiting_for_source } = (await subject.status()).replication
  ctx.check('server:a-forced-snapshot-ends-the-wait', !wrong.length && !waiting_for_source, `${Date.now() - told} ms; ${wrong.join(' || ')} ${waiting_for_source?.message ?? ''}`)
  await promote(replica)
  await subject.sql(round(3))
  await subject.prove()
})

/** The mirror waits for a server and is set to poll it instead. Polling reads tables, not a log: nothing is waited for any more, and tables are copied again. */
const polled = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  await exact(subject, 'ahead-of-the-replica')
  await pointAt(subject, replica)
  const { faults } = await standsStill(subject, 5)
  ctx.check('server:stands-still-until-it-is-polled', !faults.length, faults.join(', '))
  await subject.ask('/mode', { mode: 'polling' })
  const { waiting_for_source } = (await subject.status()).replication
  ctx.check('server:a-polled-server-is-not-waited-for', !waiting_for_source, waiting_for_source?.message)
  // At once, before a cycle has polled any table; and to its end, which the acceptance does not promise.
  const asked = await subject.api<{ run_id: string }>(`${subject.path}/tables/a_side/resync`, 'POST').then(({ run_id }) => run_id, error => String(error))
  let run: Run | undefined
  await until('the copy that was asked for ends', async () => { run = (await subject.activity()).find(run => run.id === asked); return Boolean(run && run.status !== 'running') }, 60_000).catch(() => {})
  ctx.check('server:a-polled-server-is-copied-from', run?.status === 'completed', `${asked}: ${JSON.stringify(run)}`)
  await until('caught up', async () => { const { replication } = await subject.status(); return replication.caught_up && !replication.waiting_for_source }, 90_000)
  await promote(replica)
  const rows = async () => JSON.stringify((await replica.root.query({ sql: `SELECT COUNT(*),SUM(seq),MAX(id) FROM ${subject.schema}.a_side`, rowsAsArray: true }))[0]).replace(/"/g, '')
  await until('it serves what the server has', async () => (await served(subject)).replace(/"/g, '') === await rows(), 60_000)
  ctx.check('server:a-polled-server-is-followed', true)
})

/**
 * The source sends a transaction and holds its commit back until a
 * semi-synchronous replica acknowledges it, which none does for longer than a
 * lost transaction is waited for. It lost nothing, and nothing is copied.
 */
const held = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  const copied = await copies(subject)
  // The server is asked for its state under its own sql_mode, in which a backslash can be a plain character.
  await statement(primary, "SET GLOBAL sql_mode=CONCAT(@@GLOBAL.sql_mode,',NO_BACKSLASH_ESCAPES'); INSTALL PLUGIN rpl_semi_sync_source SONAME 'semisync_source.so'; SET GLOBAL rpl_semi_sync_source_timeout=600000; SET GLOBAL rpl_semi_sync_source_enabled=ON")
  const writer = await primary.connect(subject.schema)
  const commit = writer.query("INSERT INTO a_side VALUES(9100,1,'held back')")
  const lands = await until('the mirror has it', async () => (await subject.replicaRows('SELECT COUNT(*) FROM a_side WHERE id=9100'))[0][0] === '1', 30_000).then(() => true, () => false)
  const { faults, message } = await standsStill(subject, 80)
  await statement(primary, 'SET GLOBAL rpl_semi_sync_source_enabled=OFF')
  await commit
  writer.destroy()
  await subject.sql(round(2))
  const wrong = await exact(subject, 'after-the-acknowledgement')
  const again = await copied()
  ctx.check('server:sent-before-it-is-committed', lands)
  ctx.check('server:stands-still-while-a-commit-is-held-back', !faults.length && message.includes('semi-synchronous'), `${faults.join(', ')} ${message}`)
  ctx.check('server:a-held-back-commit-copies-nothing', !again.length && !wrong.length, [...again, ...wrong].join(' || '))
  await subject.prove()
})

/** The replica never got the last writes the mirror holds: they are gone at the source, and have to go here. */
const lost = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  const wrong = await exact(subject, 'ahead-of-the-replica')
  const copied = await copies(subject)
  await promote(replica)
  await pointAt(subject, replica)
  wrong.push(...await exact(subject, 'quiet-after-the-loss', 180_000))
  const again = await copied()
  await subject.sql(round(3))
  ctx.check('server:what-was-lost-is-copied', again.length > 0, wrong.join(' || '))
  ctx.check('server:what-was-lost-is-gone', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * A copy of everything does not find some of the tables, which are retired,
 * and later the source has them again without a word of it in the log: the DSN
 * led to another server for a while, or the statements are in parts that were
 * purged, all of them or all but the DROP. They are copied and followed again, through a stop between the two,
 * and until then the mirror does not claim to be caught up. One that is
 * dropped for good keeps its rows and stays out.
 */
const backAgain = (ctx: Context, how: 'server' | 'purges' | 'drop') => pair(ctx, async (subject, primary, replica) => {
  const row = (table: string) => subject.meta(db => db.query('SELECT state,orphaned_at IS NOT NULL AS retired,copy_complete AS whole FROM tables WHERE name=?').get(table)) as { state: string; retired: number; whole: number }
  const tables = ['b_doomed', 'k_notes', 'z_tail']
  // And the copy that did not find them is over: one that is cut short is made again in full, and finds them.
  // After a start, or under a new DSN, nothing is caught up before the cycle that made the copy has ended.
  const retired = async (names: string[]) => until('they are retired', async () => names.every(name => row(name).retired === 1) && (await subject.status()).replication.caught_up, 60_000)
  const site = 'supervisor.after_table_back'
  const other = new Source(false, ['--server-id=955'])
  try {
    if (how === 'server') {
      await other.start()
      const connection = await other.connect()
      try { await connection.query(`CREATE DATABASE ${subject.schema}; USE ${subject.schema}; ${Subject.small('a_side', 3, 'other')} ${subject.createSubject('other')}`) } finally { connection.destroy() }
      await subject.configure({ dsn: subject.directDsn(other) })
      await retired(tables)
      await ctx.stop()
      await subject.sql('DROP TABLE z_tail')
      await ctx.start(site)
      await subject.configure({ dsn: subject.directDsn(primary) }).catch(() => {})
    } else {
      const purge = async () => {
        await statement(primary, 'FLUSH BINARY LOGS')
        const [logs] = await primary.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true })
        await statement(primary, `PURGE BINARY LOGS TO '${(logs as unknown[][]).at(-1)![0]}'`)
      }
      // A replica that reads a log keeps it from being purged.
      await promote(replica)
      await ctx.stop()
      await subject.sql('DROP TABLE b_doomed, k_notes, z_tail')
      if (how === 'purges') await purge()
      await ctx.start()
      await retired(tables)
      const copied = ctx.logLines(/cdc\.resnapshot db=/).length > 0
      ctx.check('server:retired-as-meant', copied === (how === 'purges'), copied ? 'by a copy' : 'by its DROP')
      await ctx.stop()
      await subject.sql(`${Subject.small('b_doomed', 30, 'again')} ${keyless('again')} ${round(4)}`)
      await purge(); await ctx.start(site)
    }
    // Every claim to be caught up is held against the rows, from here on.
    const false_claims = new Set<string>()
    const watch = async () => {
      const { replication } = await subject.status()
      if (!replication.caught_up) return
      for (const table of ['b_doomed', 'k_notes']) if (row(table).retired) false_claims.add(`caught up while ${table} is retired and the source has it`)
    }
    const deadline = Date.now() + 60_000
    while (ctx.alive && Date.now() < deadline) { await watch().catch(() => {}); await Bun.sleep(100) }
    await ctx.fired(site)
    const between = ['b_doomed', 'k_notes'].map(table => `${table} ${JSON.stringify(row(table))}`).join(', ')
    await ctx.start()
    await until('they are copied', async () => { await watch(); return ['b_doomed', 'k_notes'].every(table => row(table).whole === 1 && row(table).retired === 0) }, 90_000)
    await subject.sql(`${round(5)}; UPDATE b_doomed SET body='later' WHERE id=3; DELETE FROM b_doomed WHERE id=4`)
    const wrong = await subject.settle('written after they are back', 60_000, ['z_tail'])
    ctx.check('server:a-table-that-is-back-is-followed', !wrong.length, `${between}; ${JSON.stringify(wrong)}`)
    ctx.check('server:not-caught-up-without-it', !false_claims.size, [...false_claims].join(', '))
    ctx.check('server:a-dropped-table-stays-out', row('z_tail').retired === 1 && row('z_tail').state === 'excluded', JSON.stringify(row('z_tail')))
    await subject.prove(undefined, ['z_tail'])
  } finally { await other.close() }
})

/**
 * Another server with other rows. Nothing names a transaction, and its log has
 * a file of the same name in which a transaction ends at the very offset the
 * mirror has reached in the first one's: the stream could go on there, with
 * neither server noticing. At any other offset the server refuses.
 */
async function byPosition(ctx: Context, image?: string) {
  const args = image ? [] : byFile
  const first = new Source(false, args, image), other = new Source(false, args, image)
  try {
    // One after the other: MariaDB's logs are told apart by the second they were begun in.
    await first.start()
    await other.start()
    const subject = new Subject(ctx, 'int', 'cdc', first)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      const filler = 'CREATE DATABASE padding; CREATE TABLE padding.filler(id BIGINT PRIMARY KEY, body LONGBLOB)'
      const fill = (source: Source, id: number, bytes: number) => statement(source, `INSERT INTO padding.filler VALUES(${id},REPEAT('x',${bytes}))`)
      await subject.sql(`${keyless('seed')} ${filler}`)
      await fill(first, 1, 8_000_000)
      await subject.land()
      const second = await other.connect()
      try {
        await second.query(`${filler}; CREATE DATABASE ${subject.schema}; USE ${subject.schema}; ${Subject.small('a_side', 90, 'other')} ${Subject.small('b_doomed', 90, 'other')} ${subject.createSubject('other')} ${Subject.small('z_tail', 90, 'other')} ${keyless('other')}`)
      } finally { second.destroy() }
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      const place = async (source: Source) => {
        const [rows] = await source.root.query({ sql: image ? 'SHOW MASTER STATUS' : 'SHOW BINARY LOG STATUS', rowsAsArray: true })
        const [file, offset] = (rows as unknown[][])[0]
        return { file: String(file), offset: Number(offset) }
      }
      // A restart opens the same log again, and that is no other server's.
      const copied = await copies(subject)
      await ctx.restart()
      await subject.sql(round(2))
      wrong.push(...await exact(subject, 'the-same-log-again'))
      const early = await copied()
      ctx.check('server:the-same-log-copies-nothing', !early.length, early.join(', '))
      const from = await place(first)
      const before = await place(other)
      await fill(other, 1, 1_000_000)
      const overhead = (await place(other)).offset - before.offset - 1_000_000
      await fill(other, 2, from.offset - (await place(other)).offset - overhead)
      const to = await place(other)
      ctx.check('server:the-position-exists-there', from.file === to.file && from.offset === to.offset, `${JSON.stringify(from)} and ${JSON.stringify(to)}`)
      await statement(other, `USE ${subject.schema}; ${round(4)}`)
      await pointAt(subject, other)
      wrong.push(...await exact(subject, 'on-the-other-server', 120_000))
      await subject.sql(round(3))
      wrong.push(...await exact(subject, 'after-writes-there'))
      ctx.check('server:the-other-server-is-followed', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { await first.close(); await other.close() }
}

/**
 * Transactions with tags, as MySQL has them since 8.3: each tag counts from
 * one, and the server lists all of them in the entry of its one UUID.
 */
async function tagged(ctx: Context) {
  const source = new Source()
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      const copied = await copies(subject)
      await subject.sql(round(1))
      const wrong = await exact(subject, 'without-a-tag')
      const under = (tag: string, n: number) => subject.sql(`SET gtid_next='AUTOMATIC:${tag}'; ${round(n)}; SET gtid_next='AUTOMATIC'`)
      await under('blue', 2)
      wrong.push(...await exact(subject, 'after-one-tag', 45_000))
      await under('red', 3); await subject.sql(round(4)); await under('blue', 5)
      wrong.push(...await exact(subject, 'after-two-tags', 45_000))
      const [[executed]] = await subject.rows('SELECT @@GLOBAL.gtid_executed')
      ctx.check('server:tags-stand-in-one-entry', !executed.includes(',') && /:blue:.*:red:/.test(executed), executed)
      const early = await copied()
      // Killed between the rows and the checkpoint: read again, the same
      // transactions have to come out as the same rows, a table without a key
      // holding each of them once.
      for (const [index, site] of ['cdc.after_ingest', 'cdc.after_first_table_sync', 'cdc.before_checkpoint_commit'].entries()) {
        await ctx.restart(site)
        const n = 20 + index * 3
        await subject.sql(round(n)); await under('blue', n + 1); await subject.sql(round(n + 2))
        await ctx.fired(site)
        await ctx.start()
        wrong.push(...await exact(subject, `killed-at-${site}`))
        early.push(...ctx.logLines(/cdc\.resnapshot db=/))
      }
      const errors = [...new Set((await subject.activity()).filter(r => r.status === 'error').map(r => `${r.kind}: ${r.error?.slice(0, 200)}`))]
      ctx.check('server:tagged-transactions-are-followed', !wrong.length && !errors.length, [...errors, ...wrong].join(' || '))
      ctx.check('server:tags-copy-nothing', !early.length, early.join(', '))
      // A first copy taken from there names them in its position.
      await subject.ask('/snapshot', { force: true })
      await until('it is copied', async () => (await subject.activity()).filter(r => r.kind === 'snapshot' && r.status === 'completed').length >= 2, 60_000)
      await subject.sql(round(6)); await under('red', 7)
      await subject.prove()
    })
  } finally { await source.close() }
}

export const serverScenarios: Scenario[] = [
  { slug: 'server-tagged-transactions', area: 'operator', promise, run: tagged },
  { slug: 'server-replica-promoted', area: 'operator', promise, run: promoted },
  { slug: 'server-replica-late', area: 'operator', long: true, promise, run: late },
  { slug: 'server-replica-own-writes', area: 'operator', promise, run: own },
  { slug: 'server-wait-ended', area: 'operator', promise, run: ended },
  { slug: 'server-wait-polled', area: 'operator', promise, run: polled },
  { slug: 'server-commit-held-back', area: 'operator', long: true, promise, run: held },
  { slug: 'server-replica-lost-writes', area: 'operator', long: true, promise, run: lost },
  { slug: 'server-tables-back-after-another', area: 'operator', promise, run: ctx => backAgain(ctx, 'server') },
  { slug: 'server-tables-back-after-purges', area: 'operator', promise, run: ctx => backAgain(ctx, 'purges') },
  { slug: 'server-tables-back-after-a-drop', area: 'operator', promise, run: ctx => backAgain(ctx, 'drop') },
  { slug: 'server-other-by-file', area: 'operator', promise, run: ctx => byPosition(ctx) },
  { slug: 'server-other-mariadb', area: 'operator', long: true, promise, run: ctx => byPosition(ctx, 'mariadb:11.4') },
]
