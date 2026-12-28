import { docker } from '../../lib'
import { purgeTo, Source, until, type Context, type Scenario } from '../harness'
import { Subject, withSubject, type Run, type Status } from '../subject'

const promise = 'crates/pintail-cdc/src/guard.rs: another server behind the same database is followed if it holds the same data, and otherwise nothing here is replaced before an operator says so'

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
/** The same without the table that only `pair` makes. */
const plain = (n: number) => round(n).replace(/INSERT INTO k_notes.*/, '')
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
  const waited = await value(replica, `SELECT WAIT_FOR_EXECUTED_GTID_SET('${executed}',45)`)
  if (waited !== '0') {
    const [rows] = await replica.root.query('SELECT LAST_ERROR_MESSAGE FROM performance_schema.replication_applier_status_by_worker UNION SELECT LAST_ERROR_MESSAGE FROM performance_schema.replication_connection_status')
    throw new Error(`the replica did not catch up: ${waited} ${JSON.stringify(rows)}`)
  }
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

/** Until the mirror has looked ten times more: a copy that is made again and again shows by then. */
async function tenMoreCycles(ctx: Context) {
  const cycles = () => ctx.logLines(/pintail cdc start db=/).length, seen = cycles()
  await until('ten more cycles', async () => cycles() >= seen + 10, 120_000)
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

/** The last changes are deletes alone, and merged away: no row says any more how far the versions went. */
async function deletesLast(subject: Subject) {
  subject.ctx.env.PINTAIL_MEMTABLE_KB = '1'
  await subject.ctx.restart()
  for (const from of [8140, 8060]) {
    await subject.sql(`DELETE FROM a_side WHERE id BETWEEN ${from} AND ${from + 59}`)
    await exact(subject, `without ${from}`)
  }
  await Bun.sleep(15_000)
}
/** The first transactions of the promoted replica have low numbers. Their rows are taken all the same. */
const afterDeletes = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await deletesLast(subject)
  await level(primary, replica)
  const copied = await copies(subject)
  await promote(replica)
  await pointAt(subject, replica)
  const wrong: string[] = []
  for (let n = 0; n < 4; n++) {
    await subject.sql(`INSERT INTO a_side VALUES(${8300 + n},${n},'after the deletes')`)
    wrong.push(...await exact(subject, `write-${n}`, 20_000))
  }
  await subject.sql("UPDATE a_side SET body='later' WHERE id IN (3,8300)")
  wrong.push(...await exact(subject, 'after-a-change', 20_000))
  const again = await copied()
  ctx.check('server:rows-after-merged-deletes-are-taken', !wrong.length, wrong.join(' || '))
  ctx.check('server:a-failover-after-deletes-copies-nothing', !again.length, again.join(', '))
  await subject.prove()
})
/** A mirror an earlier release left with deletes as its last changes goes on from there on the same server. */
const deletesThenUp = (ctx: Context) => pair(ctx, async subject => {
  await deletesLast(subject)
  const copied = await copies(subject)
  await ctx.upgrade()
  const wrong = await exact(subject, 'up')
  await subject.sql(round(2))
  wrong.push(...await exact(subject, 'written-after'))
  await ctx.restart()
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'after-a-restart'))
  const again = await copied()
  ctx.check('server:an-upgrade-after-deletes-copies-nothing', !again.length, again.join(', '))
  ctx.check('server:an-upgrade-after-deletes-is-exact', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/** Takes `source` through the steps of its GTID mode, each of which begins a new file of its log. */
const throughModes = async (source: Source, ...modes: string[]) => { for (const mode of modes) await statement(source, `SET GLOBAL gtid_mode=${mode}`) }
const down = ['ON_PERMISSIVE', 'OFF_PERMISSIVE'], up = ['ON_PERMISSIVE', 'ON']
type Nameless = 'own-file' | 'own-file-then-named' | 'same-file' | 'through-off' | 'then-started-over' | 'while-running' | 'long-while-running'
/**
 * Transactions without a name count for nothing in what a source has executed,
 * and it steps over a file of its log that holds only such. The mirror begins
 * at its own place then, is refused there, and copies everything once.
 */
const nameless = (ctx: Context, how: Nameless) => alone(ctx, async (subject, source) => {
  const put = (id: number) => `INSERT INTO ${subject.schema}.a_side VALUES(${id},1,'nameless')`
  const running = how.endsWith('running')
  const copied = await copies(subject)
  if (!running) await ctx.stop()
  await throughModes(source, ...(how === 'same-file' ? ['ON_PERMISSIVE'] : how === 'through-off' ? [...down, 'OFF'] : down))
  await statement(source, how === 'same-file' ? `${put(20_001)}; SET gtid_next='ANONYMOUS'; ${put(20_000)}; SET gtid_next='AUTOMATIC'` : put(20_000))
  if (how === 'long-while-running') { await Bun.sleep(20_000); await statement(source, put(20_002)) }
  await throughModes(source, ...(how === 'same-file' ? ['ON'] : how === 'through-off' ? ['OFF_PERMISSIVE', ...up] : up))
  if (!['own-file', 'same-file', 'then-started-over'].includes(how)) await statement(source, put(20_003))
  if (how === 'then-started-over') {
    const had = (await value(source, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')
    await statement(source, `RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged='${had}'`)
  }
  if (!running) await ctx.start()
  if (how === 'then-started-over') {
    // Level is said only when the row is here, not while it is asked for or copied.
    const early: string[] = []
    let looks = 0
    for (const end = Date.now() + 60_000; Date.now() < end; looks++) {
      const { caught_up, watermark } = (await subject.status()).replication
      const here = Number((await subject.replicaRows('SELECT COUNT(*) FROM a_side WHERE id=20000').catch(() => [[0]]))[0]?.[0])
      if (caught_up && !here) early.push(String(watermark))
      if (caught_up && here) break
      await Bun.sleep(20)
    }
    ctx.check('server:level-only-with-the-row', !early.length && looks > 1, `${looks} looks, ${early.join(', ')}`)
  }
  const wrong = await exact(subject, 'named-again', 90_000)
  const taken = await copied()
  if (!running) ctx.check('server:nameless-writes-cost-one-copy', taken.length === 1, taken.join(', '))
  await statement(source, `${put(20_009)}; DELETE FROM ${subject.schema}.a_side WHERE id=20000`)
  wrong.push(...await exact(subject, 'written-after'))
  ctx.check('server:nameless-writes-are-not-lost', !wrong.length, wrong.join(' || '))
  await subject.prove()
})
/** One server of the scenario's own, and a mirror that is level with it. */
async function alone(ctx: Context, body: (subject: Subject, source: Source) => Promise<void>) {
  const source = new Source()
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      if (wrong.length) throw new Error(wrong.join())
      await body(subject, source)
    })
  } finally { await source.close() }
}
const lastFile = async (source: Source) => {
  const [logs] = await source.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true })
  return String((logs as unknown[][]).at(-1)![0])
}
const purgeAll = async (source: Source) => statement(source, `PURGE BINARY LOGS TO '${await lastFile(source)}'`)
const nextFiles = (source: Source) => statement(source, 'FLUSH BINARY LOGS; FLUSH BINARY LOGS; FLUSH BINARY LOGS')
/**
 * A source at rest begins new files and drops the old ones, and nothing is
 * copied. The place of the mirror follows. Where it could not, as it did not run,
 * the files in between may have held a transaction without a name: the log says
 * that they were not looked through. A place an earlier release left did not
 * follow, and says nothing.
 */
const atRest = (ctx: Context, how: 'followed' | 'stopped' | 'earlier') => alone(ctx, async (subject, source) => {
  const file = () => subject.meta(db => db.query('SELECT binlog_file FROM checkpoints WHERE db_id=?').get(subject.id)) as { binlog_file: string }
  const copied = await copies(subject)
  if (how === 'stopped') await ctx.stop()
  await nextFiles(source)
  if (how === 'followed') {
    // To the last of them: a place in one between is in a file that goes.
    const last = await lastFile(source)
    await until(`the place follows to ${last}`, async () => file().binlog_file === last, 30_000)
  }
  if (how === 'earlier') await Bun.sleep(5_000)
  await purgeAll(source)
  const early = how === 'stopped' ? [] : await copied()
  await (how === 'stopped' ? ctx.start() : how === 'earlier' ? ctx.upgrade() : ctx.restart())
  const wrong = await exact(subject, 'at-rest')
  await subject.sql(round(2))
  wrong.push(...await exact(subject, 'written-after'))
  const taken = [...early, ...await copied()]
  ctx.check('server:a-source-at-rest-costs-nothing', !taken.length, taken.join(', '))
  if (how === 'stopped') ctx.check('server:the-log-says-what-was-not-looked-at', ctx.logLines(/goes on by GTIDs, and did not look for transactions without one after \S+:\d+ in the log/).length === 1)
  ctx.check('server:a-source-at-rest-is-exact', !wrong.length, wrong.join(' || '))
  await subject.prove()
})
/**
 * A running mirror opens the log anew in every cycle. A source that begins a
 * new file between two of them, and drops the one the mirror stands in, has
 * taken nothing from it: all of that file was read. Only a transaction in it
 * that was not read costs a copy, and then it has to.
 */
const purgedBetweenCycles = (ctx: Context, how: 'at-rest' | 'written-after' | 'unread') => alone(ctx, async (subject, source) => {
  const rounds = [2, 3, 4], wrong: string[] = []
  const copied = await copies(subject)
  for (const n of rounds) {
    let open = () => {}
    subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
    const held = subject.proxy.heldStreams
    try {
      await until('a stream was asked for', async () => subject.proxy.heldStreams > held, 60_000)
      if (how === 'unread') await subject.sql(round(n))
      await statement(source, 'FLUSH BINARY LOGS')
      await purgeAll(source)
      if (how === 'written-after') await subject.sql(round(n))
    } finally {
      subject.proxy.streamGate = undefined
      open()
    }
    wrong.push(...await exact(subject, `purged-${n}`, 90_000))
    // A row that arrives by the stream after it: whatever the purge led to is over.
    await subject.sql(`INSERT INTO a_side VALUES(${7500 + n},${n},'later')`)
    wrong.push(...await exact(subject, `later-${n}`, 90_000))
  }
  const taken = await copied()
  ctx.check('server:a-purge-between-cycles-costs-what-it-must', taken.length === (how === 'unread' ? rounds.length : 0), `${taken.length} copies in ${rounds.length} rounds: ${taken.join(', ')}`)
  ctx.check('server:a-purge-between-cycles-is-exact', !wrong.length, wrong.join(' || '))
  await subject.prove()
})
/** Everything as usual under both releases and between them, and not one copy. */
const ordinaryUpgrade = (ctx: Context) => alone(ctx, async (subject, source) => {
  const copied = await copies(subject)
  const taken: string[] = [], wrong: string[] = []
  let n = 2
  for (const [what, step] of [['restart', () => ctx.restart()], ['upgrade', () => ctx.upgrade()], ['restart', () => ctx.restart()], ['back', () => ctx.goBack()], ['up-again', () => ctx.upgrade()]] as const) {
    for (const when of ['before', 'meanwhile']) {
      if (when === 'before') await nextFiles(source)
      taken.push(...(when === 'before' ? [] : await copied()))
      if (when === 'before') await subject.sql(round(n++))
      wrong.push(...await exact(subject, `${what}-${when}`))
      if (when === 'before') { await nextFiles(source); taken.push(...await copied()); await step() }
    }
  }
  ctx.check('server:releases-change-without-a-copy', !taken.length, taken.join(', '))
  ctx.check('server:releases-change-without-a-loss', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * The log is looked at in two cases. Right before a copy it is asked at an offset whose
 * it is. Where a source has begun a new file, what was written before without a GTID is
 * looked for by the names of the transactions, once, and the file before is opened at an
 * offset to tell whose log it is, as in 0.1.9.
 */
const looksAtTheLogInTwoCases = (ctx: Context) => alone(ctx, async (subject, source) => {
  const { proxy } = subject
  const cycles = async (n: number) => {
    const before = ctx.logLines(/pintail cdc start db=/).length
    await until(`${n} cycles`, async () => ctx.logLines(/pintail cdc start db=/).length >= before + n, 120_000)
  }
  const asked: string[] = []
  let n = 2
  const step = async (what: string, act: () => Promise<unknown>, byName = [0, 0], byOffset = [0, 0]) => {
    proxy.looks = { byName: 0, byOffset: 0 }
    await act()
    await subject.sql(round(n++))
    const wrong = await exact(subject, what)
    await cycles(3)
    if (wrong.length) throw new Error(wrong.join())
    const { looks } = proxy
    const said = `${what}: ${looks.byName} by name, ${looks.byOffset} at an offset`
    subject.notes.push(said)
    if (([[looks.byName, byName], [looks.byOffset, byOffset]] as [number, number[]][]).some(([n, [least, most]]) => n < least || n > most)) asked.push(said)
  }
  await step('upgrade', () => ctx.upgrade())
  await step('start', () => ctx.restart())
  await step('20 cycles', () => cycles(20))
  await step('probe', () => subject.api(`${subject.path}/probe`))
  await step('reconcile', () => subject.ask('/tables/a_side/reconcile'))
  await step('resync', () => subject.ask('/tables/a_side/resync'), [0, 0], [1, 1])
  await step('5 new files', async () => { for (let file = 0; file < 5; file++) { await statement(source, 'FLUSH BINARY LOGS'); await cycles(3) } }, [0, 5], [0, 5])
  await step('at rest after them', () => cycles(20))
  await step('a new file between two streams', async () => { await ctx.stop(); await statement(source, 'FLUSH BINARY LOGS'); await ctx.start() }, [1, 1], [0, 1])
  ctx.check('server:the-log-is-looked-at-in-two-cases', !asked.length, asked.join(', '))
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
 * While the source does not give every transaction a GTID the mirror waits and
 * says for what, and copies nothing. It goes on by itself, after one copy:
 * whether something was written without a GTID meanwhile, nobody can tell. The
 * cycles after it copy nothing more.
 */
const waitsForMode = (ctx: Context, mode: 'ON_PERMISSIVE' | 'OFF_PERMISSIVE' | 'OFF') => alone(ctx, async (subject, source) => {
  const steps = ['ON_PERMISSIVE', 'OFF_PERMISSIVE', 'OFF'], to = steps.slice(0, steps.indexOf(mode) + 1)
  const back = [...to.slice(0, -1).reverse(), 'ON']
  const wrong: string[] = [], faults: string[] = [], taken: string[][] = []
  for (const nameless of [false, true]) {
    const copied = await copies(subject)
    const full = () => ctx.logLines(/cdc\.resnapshot db=/), before = full().length
    await throughModes(source, ...to)
    await until('it waits', async () => Boolean((await subject.status()).replication.waiting_for_source), 30_000)
    if (nameless) await statement(source, `SET gtid_next='${mode === 'ON_PERMISSIVE' ? 'ANONYMOUS' : 'AUTOMATIC'}'; INSERT INTO ${subject.schema}.a_side VALUES(20000,1,'nameless'); SET gtid_next='AUTOMATIC'`)
    const stood = await standsStill(subject, 10)
    faults.push(...stood.faults)
    if (!stood.message.includes(`gtid_mode = ${mode}.`) || !/gtid_mode is ON/.test(stood.message) || !/polling/.test(stood.message)) faults.push(`says: ${stood.message}`)
    const { waiting_for_source: wait } = (await subject.status()).replication
    if (wait?.needs_confirmation || wait?.confirm) faults.push('asks for a confirmation')
    // The log starts over with the process.
    const early = full().slice(before)
    if (nameless) { await ctx.restart(); faults.push(...(await standsStill(subject, 5)).faults); early.push(...full()) }
    if (early.length) faults.push(`copied while it waited: ${early.join(', ')}`)
    await throughModes(source, ...back)
    wrong.push(...await exact(subject, `named-again-${nameless}`, 90_000))
    await subject.sql(round(nameless ? 3 : 2))
    wrong.push(...await exact(subject, `written-after-${nameless}`))
    await tenMoreCycles(ctx)
    wrong.push(...await exact(subject, `ten-cycles-after-${nameless}`))
    taken.push(await copied())
  }
  ctx.check('server:another-mode-costs-one-copy', taken.every(copies => copies.length === 1 && /did not have gtid_mode = ON/.test(copies[0])), JSON.stringify(taken))
  ctx.check('server:it-waits-for-the-mode', !faults.length, faults.join(' || '))
  ctx.check('server:the-wait-ends-by-itself', !wrong.length, wrong.join(' || '))
  await subject.prove()
})
/** A database that is added meanwhile has its first copy, and waits from there. */
async function addedInMode(ctx: Context) {
  const source = new Source()
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await throughModes(source, ...down)
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      const copied = await copies(subject)
      await until('it waits', async () => Boolean((await subject.status()).replication.waiting_for_source), 60_000)
      await statement(source, `INSERT INTO ${subject.schema}.a_side VALUES(20000,1,'nameless')`)
      const { faults } = await standsStill(subject, 10)
      const early = (await copied()).filter(copy => !/^snapshot/.test(copy))
      if (early.length) faults.push(`copied while it waited: ${early.join(', ')}`)
      ctx.check('server:an-added-database-waits', !faults.length, faults.join(' || '))
      await throughModes(source, ...up)
      const wrong = await exact(subject, 'named-again', 90_000)
      await subject.sql(plain(2))
      wrong.push(...await exact(subject, 'written-after'))
      await tenMoreCycles(ctx)
      const taken = ctx.logLines(/cdc\.resnapshot db=/)
      ctx.check('server:an-added-database-is-copied-once-more', taken.length === 1 && /did not have gtid_mode = ON/.test(taken[0]), taken.join(', '))
      ctx.check('server:an-added-database-goes-on', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}
/** What the first server wrote without a GTID is not in the way of the next, and cannot be told from its log. */
const modeThenFailover = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  const copied = await copies(subject)
  await throughModes(primary, 'ON_PERMISSIVE')
  await until('it waits', async () => Boolean((await subject.status()).replication.waiting_for_source), 30_000)
  await promote(replica)
  await subject.configure({ dsn: subject.directDsn(replica) })
  await subject.follow(replica)
  await subject.sql(round(2))
  const wrong = await exact(subject, 'on-the-other-server', 90_000)
  await tenMoreCycles(ctx)
  const taken = await copied()
  ctx.check('server:a-switch-after-another-mode-copies', taken.length === 1 && /did not have gtid_mode = ON/.test(taken[0]), taken.join(', '))
  ctx.check('server:a-switch-after-another-mode-loses-nothing', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * The next server is in a file of the same name, and writes nothing at first.
 * The place becomes its own all the same, and what it writes without a GTID
 * while the mirror is stopped is missed there.
 */
const namelessAfterASwitch = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  const file = async (source: Source) => String(((await source.root.query({ sql: 'SHOW BINARY LOG STATUS', rowsAsArray: true }))[0] as unknown[][])[0][0])
  await level(primary, replica)
  while (await file(replica) < await file(primary)) await statement(replica, 'FLUSH BINARY LOGS')
  while (await file(primary) < await file(replica)) await statement(primary, 'FLUSH BINARY LOGS')
  // The offset is one that the other server's file does not have.
  await subject.sql(`INSERT INTO a_side VALUES(9000,1,'level')`)
  const wrong = await exact(subject, 'level-in-one-file')
  await level(primary, replica)
  const copied = await copies(subject)
  await promote(replica)
  await subject.configure({ dsn: subject.directDsn(replica) })
  await subject.follow(replica)
  // Some looks at it, with nothing new there.
  await Bun.sleep(5_000)
  wrong.push(...await exact(subject, 'at-rest-on-the-other'))
  const early = await copied()
  await ctx.stop()
  await throughModes(replica, ...down)
  await statement(replica, `INSERT INTO ${subject.schema}.a_side VALUES(20000,1,'nameless')`)
  await throughModes(replica, ...up)
  await ctx.start()
  wrong.push(...await exact(subject, 'named-again', 90_000))
  const taken = await copied()
  ctx.check('server:a-switch-copies-nothing', !early.length, early.join(', '))
  ctx.check('server:nameless-writes-after-a-switch-cost-one-copy', taken.length === 1, taken.join(', '))
  ctx.check('server:nameless-writes-after-a-switch-are-not-lost', !wrong.length, wrong.join(' || '))
  await subject.prove()
})
/**
 * Two servers answer at one address, now the one and now the other, and the mode of one is on its way
 * for as long as an operator likes. The mirror waits where that one answers, and copies nothing. Where
 * the other one does, it goes on after one copy: the first can have written something without a GTID since
 * it was asked last. While the same one answers, nothing more is copied. Where each connection goes to
 * another one there is no saying how often the server changed for the mirror: the rows alone are
 * compared there. Release 0.1.9 copied 185 times here in one run, and this one 32 to 42 times in four.
 */
const modeInTurn = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  // What set the replica up is in both, as in two that were made from one.
  const setUp = (await value(replica, `SELECT GTID_SUBTRACT(@@GLOBAL.gtid_executed,'${(await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')}')`)).replaceAll('\n', '')
  await statement(primary, `SET GLOBAL gtid_purged='+${setUp}'`)
  const wrong = await exact(subject, 'landed')
  const full = () => subject.ctx.logLines(/cdc\.resnapshot db=/).length
  const others: string[] = []
  const costs = async (what: string, copies: number, body: () => Promise<void>) => {
    const before = full()
    await body()
    if (full() - before !== copies) others.push(`${what}: ${full() - before} copies, and not ${copies}`)
  }
  await throughModes(primary, 'ON_PERMISSIVE')
  let row = 30_000
  // By turns: first the one that is not ON, then the other, each of them twice.
  for (let n = 0; n < 8; n++) {
    const isDown = n % 2 === 0
    for (const again of [false, true]) await costs(`turn ${n}${again ? ', once more' : ''}`, isDown || again ? 0 : 1, async () => {
      subject.proxy.among = [isDown ? primary : replica]
      subject.proxy.cut(); subject.proxy.restore()
      await subject.sql(`INSERT INTO a_side VALUES(${row++},${n},'in-turn')`)
      if (!isDown) { await level(primary, replica); wrong.push(...await exact(subject, `turn-${n}-${again}`, 90_000)) }
      await Bun.sleep(5_000)
    })
  }
  // Any of them for each connection.
  subject.proxy.among = [primary, replica]
  for (let n = 0; n < 8; n++) {
    subject.proxy.cut(); subject.proxy.restore()
    await subject.sql(`INSERT INTO a_side VALUES(${row++},${n},'in-turn')`)
    await Bun.sleep(5_000)
  }
  // The one that is ON answers last, and what is owed for the other one is copied there.
  subject.proxy.among = [replica]
  subject.proxy.cut(); subject.proxy.restore()
  await level(primary, replica)
  wrong.push(...await exact(subject, 'the-other-one-last', 90_000))
  await tenMoreCycles(ctx)
  const early = full()
  subject.proxy.among = [primary, replica]
  await throughModes(primary, 'ON')
  await subject.sql("INSERT INTO a_side VALUES(30100,1,'both-on')")
  await level(primary, replica)
  wrong.push(...await exact(subject, 'both-on', 90_000))
  await tenMoreCycles(ctx)
  ctx.check('server:servers-in-turn-lose-nothing', !wrong.length, wrong.join(' || '))
  ctx.check('server:a-mode-on-its-way-beside-another-costs-one-copy-for-each-change', !others.length, others.join(', '))
  ctx.check('server:and-one-when-it-is-back', full() === early + 1, `${full() - early} copies`)
  console.log(`in turn: ${full()} full copies`)
  await subject.prove()
})

/** The wait is over, and the stream fails before it begins. The one copy for the other mode is made all the same, and no second one. */
const waitEndsBadly = (ctx: Context, how: 'cut' | 'mode') => alone(ctx, async (subject, source) => {
  const copied = await copies(subject)
  const waits = async () => Boolean((await subject.status()).replication.waiting_for_source)
  await throughModes(source, ...down)
  await until('it waits', waits, 30_000)
  let open = () => {}
  subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
  const before = subject.proxy.heldStreams
  await throughModes(source, ...up)
  await until('a stream is asked for', async () => subject.proxy.heldStreams > before, 30_000)
  subject.proxy.streamGate = undefined
  if (how === 'mode') { await throughModes(source, 'ON_PERMISSIVE'); open(); await Bun.sleep(3_000); await until('it waits again', waits, 30_000); await throughModes(source, 'ON') }
  else { subject.proxy.cut(); open(); await Bun.sleep(3_000); subject.proxy.restore() }
  const wrong = await exact(subject, 'named-again', 90_000)
  await subject.sql(round(2))
  wrong.push(...await exact(subject, 'written-after'))
  await tenMoreCycles(ctx)
  const taken = await copied()
  ctx.check('server:a-stream-that-fails-costs-no-second-copy', taken.length === 1 && /did not have gtid_mode = ON/.test(taken[0]), taken.join(', '))
  ctx.check('server:the-wait-ends-by-itself', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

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
  ctx.check('server:says-why-since-when-and-what-to-do', /lacks \d+ transactions.*since \d{4}-.*goes on by itself.*for an operator to say.*forced snapshot/.test(first.message), first.message)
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
  await confirm(subject)
  const wrong = await exact(subject, 'after-the-forced-snapshot', 40_000)
  const { waiting_for_source } = (await subject.status()).replication
  ctx.check('server:a-forced-snapshot-ends-the-wait', !wrong.length && !waiting_for_source, `${Date.now() - told} ms; ${wrong.join(' || ')} ${waiting_for_source?.message ?? ''}`)
  await promote(replica)
  await subject.sql(round(3))
  await subject.prove()
})

/** The mirror waits for a server and is set to poll it instead. That says nothing of whose rows those are: it waits on, and once the server is confirmed its tables are copied, and polled. */
const polled = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  await exact(subject, 'ahead-of-the-replica')
  await pointAt(subject, replica)
  const { faults } = await standsStill(subject, 5)
  await subject.ask('/mode', { mode: 'polling' })
  faults.push(...(await standsStill(subject, 15)).faults)
  const refused = await subject.api(`${subject.path}/tables/a_side/resync`, 'POST').then(() => 'accepted', String)
  if (!refused.includes('409')) faults.push(`a copy of a table is ${refused}`)
  ctx.check('server:polling-does-not-get-round-the-wait', !faults.length && !notLive(subject).length, `${faults.join(', ')} ${JSON.stringify(notLive(subject))}`)
  await confirm(subject)
  await until('caught up', async () => { const { replication } = await subject.status(); return replication.caught_up && !replication.waiting_for_source }, 90_000)
  // To its end, which the acceptance does not promise.
  const asked = await subject.api<{ run_id: string }>(`${subject.path}/tables/a_side/resync`, 'POST').then(({ run_id }) => run_id, String)
  let run: Run | undefined
  await until('the copy that was asked for ends', async () => { run = (await subject.activity()).find(run => run.id === asked); return Boolean(run && run.status !== 'running') }, 60_000).catch(() => {})
  ctx.check('server:a-polled-server-is-copied-from', run?.status === 'completed', `${asked}: ${JSON.stringify(run)}`)
  await promote(replica)
  await statement(replica, `USE ${subject.schema}; ${round(3)}`)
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

/** Waits until the mirror asks for a decision, and returns what it says. */
async function asks(subject: Subject, timeout = 30_000) {
  let wait: Status['replication']['waiting_for_source']
  await until('it asks an operator', async () => { wait = (await subject.status()).replication.waiting_for_source; return Boolean(wait?.needs_confirmation) }, timeout)
  return wait!
}
const uuid = (source: Source) => value(source, 'SELECT @@server_uuid')
/** Tables that are not as they were: every one here is live and whole. A source that cannot be reached is an error of all of them. */
const notLive = (subject: Subject) => subject.meta(db => db.query("SELECT name,state FROM tables WHERE db_id=? AND (orphaned_at IS NOT NULL OR copy_complete=0 OR state NOT IN ('streaming','polling','error'))").all(subject.id)) as { name: string; state: string }[]
/** The operator's word that this server is the right one. */
const confirm = async (subject: Subject) => subject.ask('/snapshot', { force: true, server: (await subject.status()).replication.waiting_for_source?.confirm })

/** The replica never got the last writes the mirror holds: they are gone at the source. Once it has had its time for them, an operator says whether they go here. */
const lost = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  await statement(replica, 'STOP REPLICA')
  await subject.sql(round(2))
  const wrong = await exact(subject, 'ahead-of-the-replica')
  const copied = await copies(subject)
  await promote(replica)
  await pointAt(subject, replica)
  const { message } = await asks(subject, 180_000)
  const { faults } = await standsStill(subject, 20)
  const early = await copied()
  ctx.check('server:a-loss-is-not-taken-over-by-itself', !early.length && !faults.length && !notLive(subject).length, [...early, ...faults, JSON.stringify(notLive(subject))].join(', '))
  ctx.check('server:a-loss-is-told', /lacks \d+ transactions.*forced snapshot/.test(message) && message.includes(await uuid(replica)) && message.includes(await uuid(primary)), message)
  await confirm(subject)
  wrong.push(...await exact(subject, 'confirmed'))
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'after-writes-there'))
  ctx.check('server:what-was-lost-is-gone', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * The connection leads to a server that has nothing to do with the mirror:
 * one with other rows in the same tables, or with an empty database, or
 * without the database. Nothing here is replaced, retired or claimed, and
 * once the connection is put right the mirror goes on where it was.
 */
const different = (ctx: Context, has: 'rows' | 'no-tables' | 'no-database') => pair(ctx, async (subject, primary) => {
  const other = new Source(false, ['--server-id=956'])
  try {
    await other.start()
    const connection = await other.connect()
    try {
      if (has !== 'no-database') await connection.query(`CREATE DATABASE ${subject.schema}`)
      if (has === 'rows') await connection.query(`USE ${subject.schema}; ${Subject.small('a_side', 3, 'other')} ${Subject.small('b_doomed', 3, 'other')} ${subject.createSubject('other')} ${keyless('other')} ${Subject.small('z_tail', 3, 'other')}`)
    } finally { connection.destroy() }
    const copied = await copies(subject)
    const before = await served(subject)
    await subject.configure({ dsn: subject.directDsn(other) })
    const faults: string[] = []
    // Before any cycle has asked: whatever is sent now has to ask by itself.
    if (has !== 'no-database') await subject.api(`${subject.path}/tables/a_side/resync`, 'POST').catch(() => {})
    for (const [suffix, method, body] of [['/snapshot', 'POST', { force: true }], ['/snapshot', 'POST', { force: true, server: 'another' }], ['/tables/z_tail', 'DELETE', undefined]] as const) {
      const answer = await subject.api(`${subject.path}${suffix}`, method, body).then(() => 'accepted', String)
      if (!/409|503/.test(answer) && has !== 'no-database') faults.push(`${method} ${suffix} ${JSON.stringify(body)}: ${answer}`)
    }
    if (has === 'no-database') {
      // The server refuses the connection itself, so there is nothing to ask it.
      await until('it fails', async () => (await subject.activity()).some(run => run.status === 'error' && /Unknown database|Access denied/.test(run.error ?? '')), 60_000)
      if ((await subject.status()).replication.caught_up) faults.push('claims to be caught up')
    } else {
      const wait = await asks(subject)
      const [here, there] = [await uuid(primary), await uuid(other)]
      ctx.check('server:a-different-server-is-called-that', wait.message.includes('this is a different server') && wait.message.includes(here) && wait.message.includes(there) && wait.read_from === here && wait.server === there, JSON.stringify(wait))
      faults.push(...(await standsStill(subject, 70)).faults)
      await ctx.restart()
      faults.push(...(await standsStill(subject, 10)).faults)
      for (const [suffix, body] of [['/tables/a_side/resync', undefined], ['/snapshot', { force: false }]] as const) {
        const answer = await subject.api(`${subject.path}${suffix}`, 'POST', body).then(() => 'accepted', String)
        if (!answer.includes('409')) faults.push(`${suffix}: ${answer}`)
      }
      const probed = await subject.api(`${subject.path}/probe`).then(() => 'stored', String)
      if (!probed.includes('409')) faults.push(`a probe of it is ${probed}`)
    }
    if (has !== 'rows') {
      // Even the operator's word retires no table for a server that has none.
      const word = await subject.api(`${subject.path}/snapshot`, 'POST', { force: true, server: await uuid(other) }).then(() => 'accepted', String)
      if (has === 'no-tables' && !(word.includes('409') && word.includes('no tables'))) faults.push(`confirmed without a table: ${word}`)
      // Each of those that were asked for, also the last: one that has not ended yet is no copy that was taken.
      if (has === 'no-database') await until('every forced copy is refused', async () => { const asked = await copied(); return asked.length > 0 && asked.every(copy => /error/.test(copy)) }, 60_000)
    }
    const now = await served(subject)
    if (now !== before) faults.push(`served ${before}, then ${now}`)
    ctx.check('server:nothing-is-replaced-by-a-different-server', !faults.length && !notLive(subject).length, `${faults.join(', ')} ${JSON.stringify(notLive(subject))}`)
    const taken = (await copied()).filter(copy => !/error/.test(copy))
    await subject.sql(round(2))
    await subject.configure({ dsn: subject.directDsn(primary) })
    const wrong = await exact(subject, 'the-connection-is-put-right')
    const again = (await copied()).filter(copy => !/error/.test(copy))
    ctx.check('server:goes-on-with-the-right-connection', !wrong.length && !taken.length && !again.length && !(await subject.status()).replication.waiting_for_source, [...wrong, ...taken, ...again].join(' || '))
    if (has === 'rows') {
      await pointAt(subject, other)
      await asks(subject)
      await confirm(subject)
      const wrong = await exact(subject, 'confirmed')
      await subject.sql(round(3))
      wrong.push(...await exact(subject, 'after-writes-there'))
      ctx.check('server:a-confirmed-server-is-followed', !wrong.length, wrong.join(' || '))
    }
    await subject.prove()
  } finally { await other.close() }
})

/**
 * The server is the right one, but its database is empty, and the log that
 * says why is purged. A copy of everything would find no table and retire all
 * of them.
 */
const emptied = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  const before = await served(subject)
  await ctx.stop()
  await statement(primary, `SET sql_log_bin=0; DROP DATABASE ${subject.schema}; CREATE DATABASE ${subject.schema}; SET sql_log_bin=1; FLUSH BINARY LOGS; CREATE DATABASE padding; FLUSH BINARY LOGS`)
  const [logs] = await primary.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true })
  await statement(primary, `PURGE BINARY LOGS TO '${(logs as unknown[][]).at(-1)![0]}'`)
  await ctx.start()
  const { message } = await asks(subject)
  const { faults } = await standsStill(subject, 10)
  const now = await served(subject)
  ctx.check('server:an-empty-database-retires-nothing', !faults.length && now === before && !notLive(subject).length, `${faults.join(', ')} ${now} ${JSON.stringify(notLive(subject))}`)
  ctx.check('server:an-empty-database-is-told', message.includes('has no tables in this database'), message)
  // The tables come back as a restored dump brings them.
  await subject.follow(primary)
  await subject.sql(`${Subject.small('a_side', 5, 'again')} ${Subject.small('b_doomed', 5, 'again')} ${subject.createSubject('again')} ${keyless('again')} ${Subject.small('z_tail', 5, 'again')}`)
  const wrong = await exact(subject, 'the-tables-are-back', 90_000)
  ctx.check('server:goes-on-with-the-tables', !wrong.length, wrong.join(' || '))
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
      await asks(subject)
      const early = tables.filter(name => row(name).retired === 1)
      ctx.check('server:nothing-is-retired-before-it-is-confirmed', !early.length, early.join())
      await confirm(subject)
      await retired(tables)
      await ctx.stop()
      await subject.sql('DROP TABLE z_tail')
      await ctx.start()
      // Back to the first one: a different server again, for what is here by now.
      await subject.configure({ dsn: subject.directDsn(primary) })
      await asks(subject)
      await confirm(subject)
    } else {
      const purge = async () => {
        await statement(primary, 'FLUSH BINARY LOGS')
        const rows = async (sql: string) => (await primary.root.query({ sql, rowsAsArray: true }))[0] as unknown[][]
        await purgeTo(await lastFile(primary), { sql: sql => statement(primary, sql), rows })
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
    let between = 'copied by the forced snapshot'
    if (how !== 'server') {
      const deadline = Date.now() + 60_000
      while (ctx.alive && Date.now() < deadline) { await watch().catch(() => {}); await Bun.sleep(100) }
      await ctx.fired(site)
      between = ['b_doomed', 'k_notes'].map(table => `${table} ${JSON.stringify(row(table))}`).join(', ')
      await ctx.start()
    }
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
      const elsewhere = await copies(subject)
      const rows = await served(subject)
      await subject.configure({ dsn: subject.directDsn(other) })
      const { message } = await asks(subject)
      const { faults } = await standsStill(subject, 10)
      await ctx.restart()
      faults.push(...(await standsStill(subject, 10)).faults)
      if (await served(subject) !== rows) faults.push('serves something else')
      ctx.check('server:a-different-server-is-called-that', message.includes('this is a different server'), message)
      await subject.sql(round(5))
      await subject.configure({ dsn: subject.directDsn(first) })
      wrong.push(...await exact(subject, 'the-connection-is-put-right'))
      const taken = await elsewhere()
      ctx.check('server:nothing-is-replaced-by-a-different-server', !faults.length && !taken.length && !wrong.length, [...faults, ...taken, ...wrong].join(' || '))
      await pointAt(subject, other)
      await asks(subject)
      await confirm(subject)
      wrong.push(...await exact(subject, 'on-the-other-server', 120_000))
      await subject.sql(round(3))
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

/** A server with other rows in the tables of the mirror, and logs of its own. */
async function stranger(subject: Subject, id: number, rows: number, origin: string, args: string[] = [], image?: string, hostname = '') {
  const other = new Source(false, [`--server-id=${id}`, ...args], image, hostname)
  await other.start()
  const connection = await other.connect()
  try { await connection.query(`CREATE DATABASE ${subject.schema}; USE ${subject.schema}; ${Subject.small('a_side', rows, origin)} ${Subject.small('b_doomed', rows, origin)} ${subject.createSubject(origin)} ${keyless(origin)} ${Subject.small('z_tail', rows, origin)}`) } finally { connection.destroy() }
  return other
}

/**
 * The primary is reset, or restored from a backup, under its old name, and
 * goes on: each new transaction takes a number the mirror has already. That
 * looks like a server that gets what it lacked, and it never gets that.
 * `seen` is whether the mirror watches the numbers come back.
 * `rotated` is whether its log has come to the same file names again, or
 * past them while it gave the numbers out.
 */
const reset = (ctx: Context, seen: boolean, rotated: boolean | 'past' = false) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  // Read before, so that the mirror knows the log it is in.
  await ctx.restart()
  await subject.sql(round(2))
  const wrong = await exact(subject, 'level-again')
  const copied = await copies(subject)
  const before = await served(subject)
  if (!seen) await ctx.stop()
  await statement(primary, 'RESET BINARY LOGS AND GTIDS')
  const write = async (from: number, count: number) => { for (let n = 0; n < count; n++) await statement(primary, `INSERT INTO ${subject.schema}.a_side VALUES(${20_000 + from + n},1,'after the reset')`) }
  // The mirror holds some 220 transactions: up to less, then past them.
  if (seen) { await write(0, 100); await asks(subject); await write(100, 400) } else {
    for (let n = 0; n < 500; n += 50) { await write(n, 50); if (rotated === 'past') await statement(primary, 'FLUSH BINARY LOGS') }
    // Up to files of the names the mirror knows, begun at another time.
    for (let n = 0; rotated === true && n < 6; n++) { await statement(primary, 'FLUSH BINARY LOGS'); await write(1_000 + n, 1) }
    await ctx.start()
  }
  const { message, confirm: name } = await asks(subject)
  const { faults } = await standsStill(subject, 20)
  await ctx.restart()
  faults.push(...(await standsStill(subject, 10)).faults)
  if (await served(subject) !== before) faults.push('serves something else')
  const resync = await subject.api(`${subject.path}/tables/a_side/resync`, 'POST').then(() => 'accepted', String)
  if (!resync.includes('409')) faults.push(`a copy of one table is ${resync}`)
  const early = await copied()
  ctx.check('server:numbers-given-out-again-are-no-progress', !faults.length && !early.length && !notLive(subject).length, [...faults, ...early, JSON.stringify(notLive(subject))].join(', '))
  ctx.check('server:a-reset-is-not-called-another-server', /history is not the one it had/.test(message) && !/different server|wrong server/.test(message) && name === await uuid(primary), message)
  await subject.follow(primary)
  await confirm(subject)
  wrong.push(...await exact(subject, 'confirmed'))
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'after-writes-there'))
  ctx.check('server:a-reset-server-is-taken-over-once-confirmed', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/** The same mistake with a database that is polled: its rows would be replaced one poll after the other, and a table that is not there retired. */
async function strangerPolled(ctx: Context) {
  const subject = new Subject(ctx, 'int', 'polling')
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.land()
    const other = await stranger(subject, 957, 3, 'other')
    try {
      await statement(other, `DROP TABLE ${subject.schema}.b_doomed, ${subject.schema}.z_tail`)
      const copied = await copies(subject)
      const before = await served(subject)
      await subject.configure({ dsn: subject.directDsn(other) })
      const wait = await asks(subject, 60_000)
      const { faults } = await standsStill(subject, 30)
      await ctx.restart()
      faults.push(...(await standsStill(subject, 10)).faults)
      if (await served(subject) !== before) faults.push('serves something else')
      const retired = subject.meta(db => db.query("SELECT name FROM tables WHERE db_id=? AND (orphaned_at IS NOT NULL OR copy_complete=0)").all(subject.id)) as unknown[]
      ctx.check('server:a-polled-database-asks-too', wait.message.includes('this is a different server') && !faults.length && !retired.length && !(await copied()).length, `${wait.message} ${faults.join(', ')} ${JSON.stringify(retired)}`)
      await subject.sql("INSERT INTO a_side VALUES(7000,1,'meanwhile'); UPDATE a_side SET body='meanwhile',seq=9 WHERE id=3")
      await subject.configure({ dsn: subject.directDsn(ctx.source) })
      const wrong = await exact(subject, 'the-connection-is-put-right')
      ctx.check('server:a-polled-database-goes-on-with-its-own', !wrong.length, wrong.join(' || '))
      await subject.prove()
    } finally { await other.close() }
  })
}

/**
 * A copy of everything from a server that was confirmed is cut short, and by
 * then the address leads to a third one. The word was for the second.
 */
const cutShort = (ctx: Context) => pair(ctx, async (subject, primary) => {
  const second = await stranger(subject, 958, 5, 'second')
  try {
    const third = await stranger(subject, 959, 7, 'third')
    try {
      // The confirmation holds for the server it was given for, and no other.
      subject.proxy.leadTo(second.host, second.port)
      const { confirm: name } = await asks(subject, 60_000)
      subject.proxy.leadTo(third.host, third.port)
      const answer = await subject.api(`${subject.path}/snapshot`, 'POST', { force: true, server: name }).then(() => 'accepted', String)
      ctx.check('server:a-confirmation-is-for-one-server', /409/.test(answer) && !notLive(subject).length, `${answer} ${JSON.stringify(notLive(subject))}`)
      subject.proxy.leadTo(second.host, second.port)
      const site = 'snapshot.before_targets'
      await ctx.restart(site)
      await subject.ask('/snapshot', { force: true, server: await uuid(second) })
      await ctx.fired(site)
      subject.proxy.leadTo(third.host, third.port)
      await ctx.start()
      const { message } = await asks(subject, 90_000)
      await Bun.sleep(10_000)
      const rows = subject.meta(db => db.query('SELECT COALESCE(SUM(rows_synced),0) AS rows FROM tables WHERE db_id=?').get(subject.id)) as { rows: number }
      ctx.check('server:a-copy-goes-on-from-its-server-alone', message.includes(await uuid(third)) && message.includes(await uuid(second)) && rows.rows === 0, `${message} ${JSON.stringify(rows)}`)
      subject.proxy.leadTo(second.host, second.port)
      await subject.follow(second)
      const wrong = await exact(subject, 'the-second-is-back', 120_000)
      await subject.sql(round(3))
      wrong.push(...await exact(subject, 'after-writes-there'))
      ctx.check('server:and-then-by-itself', !wrong.length, wrong.join(' || '))
      await subject.prove()
    } finally { await third.close() }
  } finally { await second.close() }
})

/**
 * Two servers without a UUID under one host name, port and number, as two
 * deployments of one manifest have them. The log of the second has the file
 * and the offset the mirror stands at, and says that it is another.
 */
async function sameName(ctx: Context) {
  const image = 'mariadb:11.4', host = 'mariadb-0'
  const first = new Source(false, [], image, host)
  try {
    await first.start()
    const subject = new Subject(ctx, 'int', 'cdc', first)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      await ctx.restart()
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      const other = await stranger(subject, 953, 90, 'other', [], image, host)
      try {
        // Past the offset in the first one's log.
        await statement(other, 'CREATE DATABASE padding; CREATE TABLE padding.filler(id INT PRIMARY KEY, body LONGBLOB)')
        for (let n = 0; n < 12; n++) await statement(other, `INSERT INTO padding.filler VALUES(${n},REPEAT('x',1000000))`)
        const copied = await copies(subject)
        const before = await served(subject)
        await subject.configure({ dsn: subject.directDsn(other) })
        await asks(subject, 60_000)
        // While a question of the log stands, no table is copied either.
        const resync = await subject.api(`${subject.path}/tables/a_side/resync`, 'POST').then(() => 'accepted', String)
        await Bun.sleep(20_000)
        const { faults } = await standsStill(subject, 5)
        if (!resync.includes('409')) faults.push(`a copy of one table is ${resync}`)
        if (await served(subject) !== before) faults.push('serves something else')
        ctx.check('server:a-log-of-another-leads-to-a-question', !faults.length && !notLive(subject).length && !(await copied()).length, `${faults.join(', ')} ${JSON.stringify(notLive(subject))}`)
        await subject.configure({ dsn: subject.directDsn(first) })
        await subject.sql(round(2))
        wrong.push(...await exact(subject, 'the-connection-is-put-right'))
        await subject.configure({ dsn: subject.directDsn(other) })
        await asks(subject, 60_000)
        await subject.follow(other)
        await confirm(subject)
        wrong.push(...await exact(subject, 'confirmed', 120_000))
        ctx.check('server:and-follows-what-is-confirmed', !wrong.length, wrong.join(' || '))
        await subject.prove()
      } finally { await other.close() }
    })
  } finally { await first.close() }
}

/**
 * A table was just copied, so its copy is ahead of the stream, and the
 * address leads elsewhere before the stream has passed it. What that server
 * says of its log is no reason to give the table up.
 */
const fenced = (ctx: Context) => pair(ctx, async (subject, primary) => {
  const other = await stranger(subject, 960, 4, 'other')
  try {
    let open = () => {}
    subject.proxy.streamPace = 1 << 30
    subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
    await ctx.restart()
    await until('the stream waits', async () => subject.proxy.heldStreams > 0, 30_000)
    await subject.sql(round(2))
    await subject.ask('/tables/a_side/resync')
    await until('the copy landed', async () => (await subject.activity()).some(run => run.kind === 'resnapshot' && run.status === 'completed'), 60_000)
    const before = await served(subject)
    subject.proxy.leadTo(other.host, other.port)
    subject.proxy.streamGate = undefined
    open()
    await asks(subject, 60_000)
    const { faults } = await standsStill(subject, 15)
    if (await served(subject) !== before) faults.push('serves something else')
    ctx.check('server:a-fence-is-kept-until-the-server-is-known', !faults.length && !notLive(subject).length, `${faults.join(', ')} ${JSON.stringify(notLive(subject))}`)
    const copied = await copies(subject)
    subject.proxy.leadTo(primary.host, primary.port)
    const wrong = await exact(subject, 'its-own-again')
    const again = await copied()
    ctx.check('server:and-nothing-is-copied-for-it', !wrong.length && !again.length, [...wrong, ...again].join(' || '))
    await subject.prove()
  } finally { await other.close() }
})

/**
 * A server without a UUID and with another host name has a log with the file
 * and the offset the mirror stands at. Before a stream has opened that log,
 * nothing it says of its tables counts. The same server in another container
 * has another host name as well, and its log says that it is the same.
 */
async function otherName(ctx: Context) {
  const image = 'mariadb:11.4'
  const first = new Source(true, [], image, 'mariadb-a')
  try {
    await first.start()
    const subject = new Subject(ctx, 'int', 'cdc', first)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      await ctx.restart()
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      const other = await stranger(subject, 953, 90, 'other', [], image, 'mariadb-b')
      try {
        await statement(other, `DROP TABLE ${subject.schema}.z_tail; CREATE DATABASE padding; CREATE TABLE padding.filler(id INT PRIMARY KEY, body LONGBLOB)`)
        for (let n = 0; n < 12; n++) await statement(other, `INSERT INTO padding.filler VALUES(${n},REPEAT('x',1000000))`)
        const copied = await copies(subject)
        const before = await served(subject)
        // No stream opens while it is paused, so none can look first.
        await subject.ask('/mode', { mode: 'paused' })
        await subject.configure({ dsn: subject.directDsn(other), mode: 'paused' })
        const faults: string[] = []
        for (const [suffix, method, body] of [['/probe', 'GET', undefined], ['/snapshot', 'POST', { force: true }], ['/tables/z_tail', 'DELETE', undefined]] as const) {
          const answer = await subject.api(`${subject.path}${suffix}`, method, body).then(() => 'accepted', String)
          if (!answer.includes('this is a different server')) faults.push(`${method} ${suffix}: ${answer}`)
        }
        if (await served(subject) !== before) faults.push('serves something else')
        ctx.check('server:no-table-is-read-before-the-log-is-known', !faults.length && !notLive(subject).filter(table => table.state !== 'paused').length, `${faults.join(' || ')} ${JSON.stringify(notLive(subject))}`)
        await subject.configure({ dsn: subject.dsn(), mode: 'paused' })
        await subject.ask('/mode', { mode: 'cdc' })
        await subject.sql(round(2))
        wrong.push(...await exact(subject, 'its-own-again'))
        await first.recreate()
        subject.proxy.leadTo(first.host, first.port)
        await subject.follow(first)
        await subject.sql(round(3))
        await subject.ask('/tables/a_side/resync')
        wrong.push(...await exact(subject, 'in-another-container'))
        const taken = (await copied()).filter(copy => !/^resnapshot/.test(copy))
        ctx.check('server:the-same-log-under-another-host-name-goes-on', !wrong.length && !taken.length, [...wrong, ...taken].join(' || '))
        await subject.prove()
      } finally { await other.close() }
    })
  } finally { await first.close() }
}

/**
 * The file the mirror stands in is purged after the source listed it, and
 * before it sends it. That is a purge like any other: everything is copied
 * again, and nobody is asked.
 */
async function purgedWhileOpening(ctx: Context) {
  const source = new Source(false, byFile)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      await ctx.stop()
      let open = () => {}
      subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
      const held = subject.proxy.heldStreams
      await ctx.start()
      await until('a stream was asked for', async () => subject.proxy.heldStreams > held, 60_000)
      await statement(source, `USE ${subject.schema}; ${round(2)}; FLUSH BINARY LOGS`)
      const [logs] = await source.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true })
      await statement(source, `PURGE BINARY LOGS TO '${(logs as unknown[][]).at(-1)![0]}'`)
      subject.proxy.streamGate = undefined
      open()
      wrong.push(...await exact(subject, 'after-the-purge', 120_000))
      const { waiting_for_source } = (await subject.status()).replication
      ctx.check('server:a-purge-while-the-log-opens-is-a-purge', !wrong.length && !waiting_for_source, `${wrong.join(' || ')} ${waiting_for_source?.message ?? ''}`)
      await subject.sql(round(3))
      wrong.push(...await exact(subject, 'after-writes'))
      ctx.check('server:and-replication-goes-on', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/** A mirror by file and offset is set to poll, as its account may read the log no more. Nothing asks for that log again. */
async function withoutALog(ctx: Context) {
  const source = new Source(false, byFile)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      await subject.sql("INSERT INTO a_side VALUES(7001,1,'streamed')")
      const wrong = await exact(subject, 'level')
      await statement(source, "REVOKE REPLICATION CLIENT, REPLICATION SLAVE ON *.* FROM 'pintail'@'%'")
      await subject.ask('/mode', { mode: 'polling' })
      await subject.sql("INSERT INTO a_side VALUES(7002,1,'polled'); UPDATE a_side SET body='polled',seq=2 WHERE id=3")
      wrong.push(...await exact(subject, 'polled', 90_000).catch(error => [String(error)]))
      const errors = [...new Set((await subject.activity()).filter(run => run.status === 'error' && /BINARY LOG|REPLICATION CLIENT/i.test(run.error ?? '')).map(run => run.error))]
      ctx.check('server:a-polled-source-needs-no-log', !wrong.length, [...wrong, ...errors.slice(0, 1)].join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/**
 * The server that sends the log is another than the one that answered the
 * queries, as behind a proxy that parts them. It was not asked who it is, so
 * nothing it sends is applied, and the cycle says why. Once one server does
 * both, replication goes on. The server takes another number between the two
 * here, which looks the same from this side.
 */
const parted = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  const copied = await copies(subject)
  await ctx.stop()
  let open = () => {}
  const split = async () => { subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve }) }
  const faults: string[] = []
  await split()
  await subject.sql(round(2))
  let held = subject.proxy.heldStreams
  await ctx.start()
  const before = await served(subject)
  for (const number of [1953, 953]) {
    await until('a stream was asked for', async () => subject.proxy.heldStreams > held, 60_000)
    held = subject.proxy.heldStreams
    await statement(primary, `SET GLOBAL server_id=${number}`)
    const release = open
    await split()
    release()
    await Bun.sleep(3_000)
    if (await served(subject) !== before) faults.push(`applied what ${number} sent`)
  }
  const said = (await subject.activity()).some(run => run.status === 'error' && /server_id 953 answers queries, and the one with server_id 1953 sends/.test(run.error ?? ''))
  ctx.check('server:nothing-is-applied-from-a-server-that-was-not-asked', !faults.length && said, `${faults.join(', ')} ${said ? '' : 'and no error says so'}`)
  subject.proxy.streamGate = undefined
  open()
  const wrong = await exact(subject, 'one-server-again')
  const again = await copied()
  ctx.check('server:goes-on-once-one-server-does-both', !wrong.length && !again.length, [...wrong, ...again].join(' || '))
  await subject.prove()
})

/**
 * The primary is lost, its replica takes over, and the primary comes back
 * from an older backup under its old UUID, as a replica of the new one. From
 * there it gets the transactions it had numbered itself. The mirror waits for
 * them and goes on, and nobody is asked for longer than it was no replica.
 */
const former = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  const dump = ['exec', primary.name, 'sh', '-c']
  const secret = 'export MYSQL_PWD=pintail-root;'
  await docker(...dump, `${secret} mysqldump -uroot --single-transaction --set-gtid-purged=ON --databases ${subject.schema} > /tmp/backup.sql`)
  const backedUp = (await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')
  await subject.sql(round(2)); await subject.sql(round(3))
  const wrong = await exact(subject, 'ahead-of-the-backup')
  await level(primary, replica)
  const all = (await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')
  const setUp = (await value(replica, `SELECT GTID_SUBTRACT(@@GLOBAL.gtid_executed,'${all}')`)).replaceAll('\n', '')
  await promote(replica)
  const copied = await copies(subject)
  subject.proxy.leadTo(replica.host, replica.port)
  await subject.follow(replica)
  await subject.sql(round(4))
  wrong.push(...await exact(subject, 'on-the-one-that-took-over'))
  const before = await served(subject)
  subject.proxy.cut()
  await statement(primary, `SET sql_log_bin=0; DROP DATABASE ${subject.schema}; SET sql_log_bin=1; RESET BINARY LOGS AND GTIDS`)
  await docker(...dump, `${secret} mysql -uroot < /tmp/backup.sql`)
  const restored = (await value(primary, 'SELECT @@GLOBAL.gtid_executed')).replaceAll('\n', '')
  if (restored !== backedUp) throw new Error(`restored to ${restored}, not ${backedUp}`)
  // A replica skips what carries its own number, so it needs a new one to get its own transactions back.
  await statement(primary, `SET GLOBAL gtid_purged='+${setUp}'; SET GLOBAL server_id=1953`)
  subject.proxy.leadTo(primary.host, primary.port)
  subject.proxy.restore()
  await asks(subject, 60_000)
  await replicate(replica, primary, false)
  await statement(primary, 'STOP REPLICA SQL_THREAD')
  const faults: string[] = []
  await until('it waits', async () => { const { waiting_for_source: wait } = (await subject.status()).replication; return Boolean(wait && !wait.needs_confirmation) }, 60_000)
  const { faults: moved } = await standsStill(subject, 15)
  faults.push(...moved)
  if ((await subject.status()).replication.waiting_for_source?.needs_confirmation) faults.push('asks an operator')
  if (await served(subject) !== before) faults.push('serves something else')
  await statement(primary, 'START REPLICA SQL_THREAD')
  await level(replica, primary)
  wrong.push(...await exact(subject, 'level-with-the-new-primary', 90_000))
  await subject.sql(round(5))
  await level(replica, primary)
  await subject.follow(primary)
  wrong.push(...await exact(subject, 'after-writes-there'))
  const again = await copied()
  ctx.check('server:a-former-primary-is-waited-for', !faults.length && !wrong.length && !again.length, [...faults, ...wrong, ...again].join(' || '))
  await subject.prove()
})

/**
 * A source without GTIDs is restarted, and killed. Its log file ends there
 * without naming the next one; the server that sends it does. The mirror goes
 * on in that file by itself.
 */
async function restarted(ctx: Context, image?: string) {
  const source = new Source(true, image ? [] : byFile, image)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.sql(keyless('seed'))
      await subject.land()
      await ctx.restart()
      await subject.sql(round(1))
      const wrong = await exact(subject, 'level')
      const copied = await copies(subject)
      let n = 2
      for (const how of ['restarted', 'killed', 'restarted-while-down']) {
        if (how === 'restarted-while-down') { await ctx.stop(); await subject.sql(round(n++)) }
        if (how === 'killed') { await source.killServer(); await source.startServer() } else await source.restartServer()
        await subject.follow(source)
        await subject.sql(round(n++))
        if (how === 'restarted-while-down') await ctx.start()
        wrong.push(...await exact(subject, how))
      }
      const again = (await copied()).filter(copy => !/^resnapshot/.test(copy))
      ctx.check('server:a-restart-of-the-source-is-followed', !wrong.length && !again.length, [...wrong, ...again].join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/**
 * The same with short logs that begin alike, restarted three times, the last
 * time while the mirror is down. An offset of the new file is then the
 * beginning of an event in the old one, so a mirror that names the wrong file
 * is not refused there: it reads on, and what it skipped is missing for good
 * once the next rotation has put the position right.
 */
async function restartedOften(ctx: Context, image?: string) {
  const source = new Source(true, image ? [] : byFile, image)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      let n = 0
      // Of one size each time, for the offsets to meet.
      const write = async () => { n++; await subject.sql(`INSERT INTO a_side VALUES(${9000 + n},${n},'w${n}'); UPDATE a_side SET body='w${n}',seq=${n} WHERE id=${20 + n}; DELETE FROM a_side WHERE id=${60 + n}`) }
      const again = async (how: () => Promise<void>) => { await how(); await subject.follow(source) }
      const wrong: string[] = []
      await write(); wrong.push(...await exact(subject, 'level'))
      await again(() => source.restartServer())
      await write(); await Bun.sleep(12_000)
      await again(async () => { await source.killServer(); await source.startServer() })
      await write(); await Bun.sleep(12_000)
      await ctx.stop()
      await write()
      await again(() => source.restartServer())
      await write()
      await ctx.start(); await Bun.sleep(12_000)
      await write(); await Bun.sleep(12_000)
      await subject.sql('FLUSH BINARY LOGS')
      await write()
      wrong.push(...await exact(subject, 'after-the-next-rotation', 120_000))
      ctx.check('server:restarts-lose-nothing', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/**
 * A polled address leads to two replicas by turns, and a third comes later.
 * Each has all that the others had when it is first met, so none is asked
 * about. Then they lag behind each other, as replicas do, for longer than a
 * server that is not known would be given.
 */
async function polledReplicas(ctx: Context) {
  const primary = new Source(), replicas = [954, 955, 956].map(id => new Source(false, [`--server-id=${id}`]))
  try {
    await Promise.all([primary, ...replicas].map(source => source.start()))
    const subject = new Subject(ctx, 'int', 'polling', primary)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      for (const replica of replicas) { await replicate(primary, replica, true); await level(primary, replica) }
      const [one, two, three] = replicas
      await subject.connectDatabase()
      subject.proxy.leadTo(one.host, one.port)
      await subject.ask('/snapshot', { force: false })
      const wrong = await exact(subject, 'landed')
      const copied = await copies(subject)
      subject.proxy.among = [one, two]
      const faults = new Set<string>()
      let asked = 0
      const watch = async (seconds: number) => {
        for (const end = Date.now() + seconds * 1000; Date.now() < end; await Bun.sleep(300)) {
          asked++
          const { waiting_for_source: wait } = (await subject.status()).replication
          if (wait) faults.add(wait.message)
        }
      }
      await subject.sql("INSERT INTO a_side VALUES(7001,1,'both'); UPDATE a_side SET body='both',seq=2 WHERE id=3; DELETE FROM a_side WHERE id=11")
      await watch(15)
      wrong.push(...await exact(subject, 'by-turns'))
      ctx.check('server:a-replica-that-has-it-all-is-polled-unasked', !faults.size && !wrong.length, [...faults, ...wrong].join(' || '))
      const failed = (await subject.activity()).filter(run => run.status === 'error').length
      // Longer than the minute one that is new would get.
      await statement(two, 'STOP REPLICA SQL_THREAD')
      for (let n = 0; n < 10; n++) { await subject.sql(`INSERT INTO a_side VALUES(${7100 + n},${n},'late'); UPDATE a_side SET seq=${n + 10} WHERE id=4`); await watch(8) }
      await statement(two, 'START REPLICA SQL_THREAD')
      await level(primary, two)
      wrong.push(...await exact(subject, 'level-again'))
      const since = (await subject.activity()).filter(run => run.status === 'error').slice(0, -failed || undefined).map(run => run.error)
      ctx.check('server:known-replicas-may-lag', !faults.size && !wrong.length && !since.length && asked > 100, [...faults, ...wrong, ...since.slice(0, 2), String(asked)].join(' || '))
      await ctx.restart()
      subject.proxy.among = [three, two]
      await subject.sql("INSERT INTO a_side VALUES(7201,1,'third')")
      await level(primary, three)
      await watch(15)
      wrong.push(...await exact(subject, 'a-third'))
      const again = await copied()
      ctx.check('server:another-replica-joins-by-itself', !faults.size && !wrong.length && !again.length, [...faults, ...wrong, ...again].join(' || '))
      await subject.prove()
    })
  } finally { for (const source of [primary, ...replicas]) await source.close() }
}

/** The mirror of a polled MariaDB, whose container can be made again behind the same address. Its host name is all that tells it from another, and changes each time. */
async function inContainers(ctx: Context, body: (subject: Subject, source: Source, again: () => Promise<void>) => Promise<void>) {
  const source = new Source(true, [], 'mariadb:11.4', 'mariadb-a')
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'polling', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      await body(subject, source, async () => {
        await source.recreate()
        subject.proxy.leadTo(source.host, source.port)
        await subject.follow(source)
      })
    })
  } finally { await source.close() }
}

/**
 * Without GTIDs nothing says whether a new name has the same data, so an
 * operator is asked, once for each. The answer copies nothing and is kept.
 */
const sameData = (ctx: Context) => inContainers(ctx, async (subject, source, again) => {
  const wrong: string[] = [], faults: string[] = []
  const copied = await copies(subject)
  const say = (server?: string) => subject.api(`${subject.path}/source`, 'POST', { server, same_data: true }).then(() => 'accepted', String)
  if (await say('mariadb-a:3306/953') === 'accepted') faults.push('accepted what nobody had asked')
  await again()
  await subject.sql("INSERT INTO a_side VALUES(7001,1,'again'); DELETE FROM a_side WHERE id=11")
  const wait = await asks(subject, 60_000)
  faults.push(...(await standsStill(subject, 10)).faults)
  if (!wait.same_data || !/same data/.test(wait.message)) faults.push(`does not offer it: ${JSON.stringify(wait)}`)
  if (await say('another:3306/953') === 'accepted') faults.push('accepted for another server')
  const answer = await say(wait.same_data)
  if (answer !== 'accepted') faults.push(answer)
  wrong.push(...await exact(subject, 'the-same-data'))
  await ctx.restart()
  await subject.sql("UPDATE a_side SET body='kept',seq=3 WHERE id=3")
  wrong.push(...await exact(subject, 'after-a-restart'))
  const early = await copied()
  ctx.check('server:the-same-data-is-said-once-and-copies-nothing', !faults.length && !wrong.length && !early.length, [...faults, ...wrong, ...early].join(' || '))
  // Another log, or another server, is no matter of the same data.
  await again()
  const next = await asks(subject, 60_000)
  ctx.check('server:each-name-is-asked-about', next.server !== wait.server && !next.aside, JSON.stringify(next))
  // Another connection leads to a server with other rows.
  const other = await stranger(subject, 957, 3, 'other', [], 'mariadb:11.4')
  try {
    const before = await served(subject)
    subject.proxy.among = [other, source]
    await say(next.server)
    const third = await asks(subject, 60_000)
    await subject.sql("INSERT INTO a_side VALUES(7003,1,'beside')")
    await Bun.sleep(15_000)
    const { replication } = await subject.status()
    const has = (await subject.replicaRows('SELECT body FROM a_side WHERE id=7003'))[0]?.[0]
    ctx.check('server:the-known-one-is-polled-while-another-is-in-question', third.server.endsWith('/957') && Boolean(replication.waiting_for_source) && has === 'beside' && before !== await served(subject), `${JSON.stringify(replication.waiting_for_source)} ${has}`)
    subject.proxy.among = []
    await subject.configure({ dsn: subject.dsn() })
    wrong.push(...await exact(subject, 'its-own-again'))
    ctx.check('server:and-nothing-of-the-other-is-taken', !wrong.length, wrong.join(' || '))
  } finally { await other.close() }
  await subject.prove()
})

/**
 * That any host name may answer is a choice of its own. Then a container is
 * made again without a question, and a server with another number is asked
 * about still. It ends when the connection is saved again.
 */
const anyHost = (ctx: Context) => inContainers(ctx, async (subject, source, again) => {
  const wrong: string[] = [], faults: string[] = []
  const copied = await copies(subject)
  const say = (body: object) => subject.api(`${subject.path}/source`, 'POST', body).then(() => 'accepted', String)
  await again()
  const { same_data: server } = await asks(subject, 60_000)
  if (await say({ server, any_host: true }) === 'accepted') faults.push('accepted for a server that is not known')
  const answer = await say({ server, same_data: true, any_host: true })
  if (answer !== 'accepted') faults.push(answer)
  for (const n of [1, 2]) {
    await again()
    await subject.sql(`INSERT INTO a_side VALUES(${7000 + n},${n},'container ${n}')`)
    wrong.push(...await exact(subject, `container-${n}`))
    if (n === 1) await ctx.restart()
  }
  const { waiting_for_source: wait, any_host: on } = (await subject.status()).replication
  if (wait) faults.push(wait.message)
  if (on !== ':3306/953') faults.push(`the status says ${on}`)
  const early = await copied()
  ctx.check('server:a-container-goes-on-under-any-host', !faults.length && !wrong.length && !early.length, [...faults, ...wrong, ...early].join(' || '))
  await subject.configure({ dsn: subject.dsn() })
  if ((await subject.status()).replication.any_host) faults.push('it is on for another connection')
  // The name it has now was never said to have the same data.
  const asked = await asks(subject, 60_000)
  await say({ server: asked.server, same_data: true })
  wrong.push(...await exact(subject, 'said-again'))
  ctx.check('server:until-the-connection-is-saved', !faults.length && !wrong.length, [...faults, ...wrong].join(' || '))
  await subject.prove()
})

/**
 * An address that leads to several replicas, one of them far behind, while
 * everything is polled, copied again, and one table is. Each job reads one
 * server, or a table would be judged by the times another made it at, and a
 * copy that hands over to change capture would miss what its other server did
 * not have yet. No cycle and no copy fails for meeting the others.
 */
const balanced = (count: 2 | 3, random: boolean, limits = '') => async (ctx: Context) => {
  const primary = new Source(), replicas = [954, 955, 956].slice(0, count).map(id => new Source(false, [`--server-id=${id}`]))
  try {
    await Promise.all([primary, ...replicas].map(source => source.start()))
    const subject = new Subject(ctx, 'int', 'polling', primary)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      // As clones have it: change capture would wait at the others for what one had numbered itself.
      for (const replica of replicas) await statement(replica, 'RESET BINARY LOGS AND GTIDS')
      for (const replica of replicas) { await replicate(primary, replica, true); await level(primary, replica) }
      // Made at another time there, as each replica that was loaded by itself has it.
      const late = replicas.at(-1)!
      await statement(late, `SET sql_log_bin=0; ALTER TABLE ${subject.schema}.a_side ENGINE=InnoDB, FORCE; ALTER TABLE ${subject.schema}.m_subject ENGINE=InnoDB, FORCE; SET sql_log_bin=1`)
      await subject.connectDatabase()
      subject.proxy.leadTo(replicas[0].host, replicas[0].port)
      await subject.ask('/snapshot', { force: false })
      const wrong = await exact(subject, 'landed')
      if (limits) await subject.configure({ dsn: subject.dsn() + limits })
      subject.proxy.among = replicas
      subject.proxy.random = random
      const cycles = () => (subject.ctx.logLines(/supervisor cycle .*kind=polling/)).length
      const known = () => (subject.meta(db => db.query("SELECT value FROM settings WHERE key='cdc.source_also.' || ?").get(subject.id)) as any)?.value.split('\n').length ?? 0
      // Until each is known: a job that meets a new one is refused there. Each cycle meets one, at random or in turn, however long it takes: of three in turn the last comes with the third, and that one stays unmet in 40 at random is one case in five millions.
      const met = cycles()
      let ended = Date.now()
      for (let polled = 0; known() !== count - 1;) {
        await Bun.sleep(200)
        if (cycles() - met > polled) { polled = cycles() - met; ended = Date.now() }
        if (polled >= 40 || Date.now() - ended > 60_000) throw new Error(`${known()} of ${count - 1} others are known after ${polled} polls, the last ${Date.now() - ended} ms ago`)
      }
      const seen = new Set((await subject.activity()).map(run => run.id))
      const faults = new Set<string>()
      const look = async () => {
        const status = await subject.status()
        if (status.replication.waiting_for_source) faults.add(status.replication.waiting_for_source.message)
      }
      const before = cycles()
      // Each checksums the large table, as its times differ from server to server. One that hangs is a fault, and one that takes long is not.
      let last = Date.now()
      for (let n = 0, seen = 0; seen < 25; n++) {
        await subject.sql(`INSERT INTO a_side VALUES(${8000 + n},${n},'polled')`); await look(); await Bun.sleep(700)
        if (cycles() - before > seen) { seen = cycles() - before; last = Date.now() }
        if (Date.now() - last > 60_000) { faults.add(`no poll ended within a minute after ${seen}`); break }
      }
      const polls = cycles() - before
      const finished = async (path: string, body?: unknown) => {
        const { run_id } = await subject.api<{ run_id: string }>(`${subject.path}${path}`, 'POST', body)
        await until('the copy ends', async () => { await look(); return (await subject.activity()).some(run => run.id === run_id && run.status !== 'running') }, 90_000)
      }
      await statement(late, 'STOP REPLICA SQL_THREAD')
      for (let n = 0; n < 6; n++) {
        await subject.sql(`INSERT INTO a_side VALUES(${7100 + n},${n},'copied'); UPDATE m_subject SET seq=${n + 2} WHERE id=19`)
        await finished('/snapshot', { force: true })
        await finished('/tables/m_subject/resync')
      }
      const failed = (await subject.activity()).filter(run => !seen.has(run.id) && run.status === 'error').map(run => `${run.kind}: ${run.error?.slice(0, 200)}`)
      const reports = subject.ctx.logLines(/replication\.error|source_in_doubt/).map(line => line.slice(0, 200))
      const holes = subject.meta(db => db.query('SELECT name,state,last_error FROM tables WHERE db_id=? AND copy_complete=0').all(subject.id))
      ctx.check('server:no-job-fails-for-meeting-another-replica', polls >= 25 && !faults.size && !failed.length && !reports.length && !holes.length, `${polls} polls; ${[...faults, ...failed.slice(0, 3), ...reports.slice(0, 2)].join(' || ')} ${JSON.stringify(holes)}`)
      // To change capture, with one that is still behind.
      await subject.configure({ mode: 'auto' })
      await subject.sql("INSERT INTO a_side VALUES(7200,1,'handover'); UPDATE m_subject SET seq=99 WHERE id=20; DELETE FROM m_subject WHERE id=21")
      await finished('/snapshot', { force: true })
      await statement(late, 'START REPLICA SQL_THREAD')
      await level(primary, late)
      await until('it streams', async () => (await subject.status()).effective_mode === 'cdc', 90_000)
      wrong.push(...await exact(subject, 'handed-over', 90_000))
      await subject.sql(plain(300))
      wrong.push(...await exact(subject, 'streamed', 90_000))
      ctx.check('server:a-handover-behind-a-balancer-loses-nothing', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { for (const source of [primary, ...replicas]) await source.close() }
}

/**
 * The source goes on to its next log file, by a rotation or because it was
 * killed, and writes nothing there. The mirror stands at the end of the file
 * before, and its jobs open that one: it is the server it was.
 */
const idleRotation = (image?: string) => async (ctx: Context) => {
  const source = new Source(true, image ? [] : byFile, image)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      await ctx.restart()
      await subject.sql("INSERT INTO a_side VALUES(7001,1,'last')")
      const wrong = await exact(subject, 'level')
      const faults: string[] = []
      for (const [how, next] of [['rotated', () => statement(source, 'FLUSH BINARY LOGS')], ['killed', async () => { await source.killServer(); await source.startServer() }]] as const) {
        await next()
        await subject.follow(source)
        for (const [suffix, method, body] of [['/probe', 'GET', undefined], ['/tables/a_side/resync', 'POST', undefined], ['/snapshot', 'POST', { force: true }]] as const) {
          const before = new Set((await subject.activity()).map(run => run.id))
          let answer = ''
          // A cycle that still waits for the source to be back holds the slot, or cannot ask it.
          await until(`${how} ${suffix}`, async () => { answer = await subject.api(`${subject.path}${suffix}`, method, body).then(() => 'accepted', String); return !/HTTP 503|is running|holds/.test(answer) }, 60_000)
          if (answer !== 'accepted') faults.push(`${how} ${suffix}: ${answer}`)
          else if (method === 'POST') await until(`${how} ${suffix} ends`, async () => (await subject.activity()).some(run => !before.has(run.id) && /snapshot/.test(run.kind) && run.status !== 'running'), 60_000)
        }
        const { waiting_for_source: wait } = (await subject.status()).replication
        if (wait) faults.push(`${how}: ${wait.message}`)
        wrong.push(...await exact(subject, how))
        await subject.sql(`UPDATE a_side SET body='${how}',seq=5 WHERE id=3`)
        wrong.push(...await exact(subject, `after-${how}`))
      }
      ctx.check('server:the-next-log-file-is-no-other-server', !faults.length && !wrong.length, [...faults, ...wrong].join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/** The source takes the connection and says nothing more, just as the mirror asks it after a purge. The cycle ends, and the next one that is answered goes on. */
async function silent(ctx: Context) {
  const source = new Source(false, byFile)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      await subject.sql("INSERT INTO a_side VALUES(7001,1,'last')")
      const wrong = await exact(subject, 'level')
      await ctx.stop()
      await subject.sql("INSERT INTO a_side VALUES(7002,1,'purged'); FLUSH BINARY LOGS; FLUSH BINARY LOGS")
      const [logs] = await source.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true })
      await statement(source, `PURGE BINARY LOGS TO '${(logs as unknown[][]).at(-1)![0]}'`)
      let asked = 0, speak = () => {}
      const spoken = new Promise<void>(resolve => { speak = resolve })
      // The first is the stream's own look, which finds the place gone.
      subject.proxy.onExecute = sql => /SHOW BINARY LOGS/.test(sql) && ++asked > 1 ? spoken : 'forward'
      await ctx.start()
      await until('the guard asks again', async () => asked > 1, 60_000)
      await until('the cycle ends', async () => (await subject.activity()).some(run => run.kind === 'cdc' && run.status === 'error'), 60_000).catch(error => { wrong.push(String(error)) })
      ctx.check('server:a-silent-source-ends-the-cycle', !wrong.length, wrong.join(' || '))
      subject.proxy.onExecute = () => 'forward'
      speak()
      wrong.push(...await exact(subject, 'it-speaks-again', 120_000))
      ctx.check('server:and-the-next-goes-on', !wrong.length, wrong.join(' || '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/** A failover on this release, back to the earlier one with more written there, and up again. Going back in place has to work, whatever this release noted about the source. */
const goneBackAndUp = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await level(primary, replica)
  const copied = await copies(subject)
  await promote(replica)
  await pointAt(subject, replica)
  await subject.sql(round(2))
  const wrong = await exact(subject, 'on-this-release')
  const early = await copied()
  ctx.check('server:the-failover-copies-nothing', !early.length, early.join(', '))
  await ctx.goBack()
  await subject.sql(round(3))
  wrong.push(...await exact(subject, 'gone-back', 120_000))
  await copied()
  await subject.sql("ALTER TABLE a_side ADD COLUMN extra INT DEFAULT 5; UPDATE a_side SET extra=7,body='back' WHERE id IN (3,4,5)")
  wrong.push(...await exact(subject, 'gone-back-and-altered'))
  await ctx.upgrade()
  await subject.sql("INSERT INTO a_side VALUES(9300,1,'up',1); UPDATE a_side SET body='up' WHERE id IN (3,4); DELETE FROM a_side WHERE id=5; INSERT INTO k_notes VALUES(30,'up')")
  wrong.push(...await exact(subject, 'up-again'))
  const up = await copied()
  ctx.check('server:nothing-is-lost-by-going-back', !wrong.length, wrong.join(' || '))
  ctx.check('server:up-again-copies-nothing', !up.length, up.join(', '))
  await subject.prove()
})

/** A table is copied for an account that may not ask where the log ends, while the stream stands before what the copy holds. The mark names transactions and no file. The earlier release reads it the same: rows of a table without a key are there once. */
const goneBackWithAMark = (ctx: Context) => pair(ctx, async (subject, primary) => {
  await statement(primary, "REVOKE REPLICATION CLIENT ON *.* FROM 'pintail'@'%'")
  let open = () => {}
  await ctx.stop()
  subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
  const held = subject.proxy.heldStreams
  try {
    await ctx.start()
    await until('a stream was asked for', async () => subject.proxy.heldStreams > held, 60_000)
    await subject.sql("INSERT INTO k_notes VALUES(50,'before the copy'),(50,'before the copy'); UPDATE k_notes SET body='changed' WHERE n=1")
    await subject.ask('/tables/k_notes/resync')
    const mark = () => subject.meta(db => db.query("SELECT key,value FROM settings WHERE key LIKE 'cdc_snapshot_fence%k_notes'").all()) as { key: string; value: string }[]
    await until('the copy', async () => (await subject.status()).tables.find(table => table.name === 'k_notes')?.state === 'streaming' && mark().length === 2, 60_000)
    await ctx.stop()
    const marks = mark()
    ctx.check('server:the-mark-is-of-no-file', marks.some(({ value }) => value === ':0') && marks.some(({ value }) => /^:0\|.+:1-/.test(value)), JSON.stringify(marks))
  } finally { subject.proxy.streamGate = undefined; open() }
  await subject.sql("INSERT INTO k_notes VALUES(51,'after it')")
  await ctx.goBack()
  await statement(primary, "GRANT REPLICATION CLIENT ON *.* TO 'pintail'@'%'")
  const wrong = await exact(subject, 'gone-back', 120_000)
  await subject.sql("INSERT INTO k_notes VALUES(52,'written there')")
  wrong.push(...await exact(subject, 'written-there'))
  await ctx.upgrade()
  await subject.sql("INSERT INTO k_notes VALUES(53,'up')")
  wrong.push(...await exact(subject, 'up-again'))
  ctx.check('server:what-the-copy-holds-is-there-once', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/**
 * The copy of a quiet table is ahead of the stream when another server takes
 * over, whose log has other files and offsets. What the copy holds is told by
 * the names of the transactions there, and what comes after it is applied, a
 * TRUNCATE and a change of the table among it. Nothing is copied.
 */
const quietAcrossAFailover = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  const marks = () => subject.meta(db => db.query("SELECT value FROM settings WHERE key LIKE 'cdc_snapshot_fence%k_notes'").all()) as { value: string }[]
  let open = () => {}
  await ctx.stop()
  subject.proxy.streamGate = new Promise<void>(resolve => { open = resolve })
  const held = subject.proxy.heldStreams
  try {
    await ctx.start()
    await until('a stream was asked for', async () => subject.proxy.heldStreams > held, 60_000)
    await subject.sql("INSERT INTO k_notes VALUES(50,'before the copy'),(50,'before the copy'); UPDATE k_notes SET body='changed' WHERE n=1")
    await subject.ask('/tables/k_notes/resync')
    await until('the copy', async () => (await subject.status()).tables.find(table => table.name === 'k_notes')?.state === 'streaming' && marks().length > 0, 60_000)
    await ctx.stop()
    ctx.check('server:the-copy-is-ahead-of-the-stream', marks().length > 0, JSON.stringify(marks()))
  } finally { subject.proxy.streamGate = undefined; open() }
  await subject.sql("INSERT INTO k_notes VALUES(51,'after the copy')")
  await level(primary, replica)
  await promote(replica)
  await statement(replica, `USE ${subject.schema}; TRUNCATE TABLE k_notes; INSERT INTO k_notes VALUES(60,'after'),(60,'after'); ALTER TABLE k_notes ADD COLUMN extra INT DEFAULT 5`)
  await ctx.start()
  const copied = await copies(subject)
  await pointAt(subject, replica)
  const wrong = await exact(subject, 'on-the-other-server')
  await subject.sql("INSERT INTO k_notes VALUES(61,'later',6); INSERT INTO a_side VALUES(7300,1,'later')")
  wrong.push(...await exact(subject, 'written-there'))
  const taken = await copied()
  ctx.check('server:a-copy-ahead-of-the-stream-goes-over', !wrong.length && !taken.length, [...wrong, ...taken].join(' || '))
  await until('the mark is gone', async () => marks().length === 0, 30_000)
  await subject.prove()
})

/** The same while polled, with two replicas behind the address, which the earlier release does not tell apart. */
async function polledBackAndUp(ctx: Context) {
  const primary = new Source(), replicas = [954, 955].map(id => new Source(false, [`--server-id=${id}`]))
  try {
    await Promise.all([primary, ...replicas].map(source => source.start()))
    const subject = new Subject(ctx, 'int', 'polling', primary)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      for (const replica of replicas) { await replicate(primary, replica, true); await level(primary, replica) }
      await subject.connectDatabase()
      subject.proxy.leadTo(replicas[0].host, replicas[0].port)
      await subject.ask('/snapshot', { force: false })
      const wrong = await exact(subject, 'landed')
      const copied = await copies(subject)
      subject.proxy.among = replicas
      await subject.sql("INSERT INTO a_side VALUES(7001,1,'new')")
      wrong.push(...await exact(subject, 'on-this-release'))
      await until('both are known', async () => subject.meta(db => db.query("SELECT 1 FROM settings WHERE key='cdc.source_also.' || ?").get(subject.id)) !== null, 60_000)
      await ctx.goBack()
      await subject.sql("INSERT INTO a_side VALUES(7002,1,'back'); UPDATE a_side SET body='back',seq=2 WHERE id=3")
      wrong.push(...await exact(subject, 'gone-back', 120_000))
      await ctx.upgrade()
      await subject.sql("INSERT INTO a_side VALUES(7003,1,'up'); DELETE FROM a_side WHERE id=12")
      wrong.push(...await exact(subject, 'up-again', 120_000))
      const { waiting_for_source: wait } = (await subject.status()).replication
      const again = await copied()
      ctx.check('server:nothing-is-lost-by-going-back', !wrong.length, wrong.join(' || '))
      ctx.check('server:up-again-asks-and-copies-nothing', !wait && !again.length, [...again, wait?.message ?? ''].join(' || '))
      await subject.prove()
    })
  } finally { for (const source of [primary, ...replicas]) await source.close() }
}

/**
 * The source has a transaction in its log, sends it, and its commit hangs in
 * the engine, as when a disk stalls. Nothing but its commit is missing. A
 * semi-synchronous replica that never answers holds a commit at just that
 * moment; the mirror does not get to know that this is why.
 */
async function hang(subject: Subject, source: Source, ctx: Context, unread = false) {
  subject.proxy.hidden = ['Rpl_semi_sync_source_wait_sessions', 'Rpl_semi_sync_master_wait_sessions']
  await statement(source, "INSTALL PLUGIN rpl_semi_sync_source SONAME 'semisync_source.so'; SET GLOBAL rpl_semi_sync_source_timeout=600000; SET GLOBAL rpl_semi_sync_source_enabled=ON")
  const [[log]] = await source.root.query({ sql: 'SHOW BINARY LOG STATUS', rowsAsArray: true }) as any
  const writer = await source.connect(subject.schema)
  writer.on('error', () => {})
  const commit = writer.query("INSERT INTO a_side VALUES(9100,1,REPEAT('hangs',8))").catch(() => {})
  await until('the mirror has it', async () => (await subject.replicaRows('SELECT COUNT(*) FROM a_side WHERE id=9100'))[0][0] === '1', 30_000)
  // Neither the files nor the log itself: only what its sessions hold is left to ask.
  if (unread) await statement(source, "SET sql_log_bin=0; REVOKE REPLICATION CLIENT, REPLICATION SLAVE ON *.* FROM 'pintail'@'%'; SET sql_log_bin=1")
  const { faults, message } = await standsStill(subject, 25)
  const wait = (await subject.status()).replication.waiting_for_source
  if (wait?.needs_confirmation !== false) faults.push('asks an operator')
  const told = ctx.reports.filter(report => report.level === 'error').map(report => report.message.slice(0, 200))
  ctx.check('server:a-commit-that-hangs-is-waited-for', !faults.length && !told.length && /lacks 1 transactions.*not finished committing/.test(message), [...faults, ...told, message].join(' || '))
  return { commit, writer, file: String(log[0]), position: String(log[1]) }
}

const hangs = (ctx: Context, unread = false) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  await ctx.restart()
  const copied = await copies(subject)
  const { commit, writer } = await hang(subject, primary, ctx, unread)
  if (unread) await statement(primary, "SET sql_log_bin=0; GRANT REPLICATION CLIENT, REPLICATION SLAVE ON *.* TO 'pintail'@'%'; SET sql_log_bin=1")
  await statement(primary, 'SET GLOBAL rpl_semi_sync_source_enabled=OFF')
  await commit
  writer.destroy()
  await subject.sql(round(2))
  const wrong = await exact(subject, 'committed')
  const again = await copied()
  ctx.check('server:it-goes-on-with-the-commit', !again.length && !wrong.length, [...again, ...wrong].join(' || '))
  await subject.prove()
})

/**
 * The commit ends and the file it is in is purged before the mirror looks again: the log cannot say any more that it is the same transaction.
 * Nobody is asked about the server, and nothing is copied: a purge says nothing against a source.
 */
const hangsAndPurged = (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  await ctx.restart()
  const copied = await copies(subject)
  const { commit, writer, file } = await hang(subject, primary, ctx)
  // The server ends no file while a commit in it hangs, so none can be purged before.
  const flusher = await primary.connect()
  flusher.on('error', () => {})
  let ended = false
  const flush = flusher.query('FLUSH BINARY LOGS').then(() => { ended = true })
  await Bun.sleep(5_000)
  console.log(`FLUSH ended while the commit hung: ${ended}`)
  subject.proxy.cut()
  await statement(primary, 'SET GLOBAL rpl_semi_sync_source_enabled=OFF')
  await commit; await flush
  writer.destroy(); flusher.destroy()
  const names = async () => ((await primary.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true }))[0] as unknown[][]).map(row => String(row[0]))
  await statement(primary, `PURGE BINARY LOGS TO '${(await names()).at(-1)}'`)
  ctx.check('server:the-file-is-purged', !(await names()).includes(file), (await names()).join(', '))
  subject.proxy.restore()
  const wrong = await exact(subject, 'committed-and-purged')
  await subject.sql(round(2))
  wrong.push(...await exact(subject, 'goes-on'))
  const again = await copied()
  const asked = ctx.reports.filter(report => report.level === 'error').map(report => report.message)
  ctx.check('server:a-purge-is-no-reset', !wrong.length && !asked.length, [...wrong, ...asked].join(' || '))
  ctx.check('server:a-purged-place-costs-no-copy', !again.length, again.join(' || '))
  await subject.prove()
})

/** The log goes on in another file while the mirror is stopped, and the last one it read cannot be looked at: somebody removed it from the disk, where the server still lists it, or the account may not ask any more. All that has a GTID in it was read, and the stream needs no list: nothing is copied. */
const unseenFile = (how: 'removed' | 'unlisted') => (ctx: Context) => pair(ctx, async (subject, primary, replica) => {
  await promote(replica)
  // Opened twice, a file is known by its beginning.
  await ctx.restart()
  await subject.sql(round(2))
  const wrong = await exact(subject, 'level')
  const copied = await copies(subject)
  await ctx.stop()
  const names = async () => ((await primary.root.query({ sql: 'SHOW BINARY LOGS', rowsAsArray: true }))[0] as unknown[][]).map(row => String(row[0]))
  const last = (await names()).at(-1)!
  await statement(primary, 'FLUSH BINARY LOGS')
  if (how === 'removed') await docker('exec', primary.name, 'rm', `/var/lib/mysql/${last}`)
  else await statement(primary, "REVOKE REPLICATION CLIENT ON *.* FROM 'pintail'@'%'")
  ctx.check('server:the-file-is-still-listed', (await names()).includes(last), (await names()).join(', '))
  await subject.sql(round(3))
  await ctx.start()
  if (how === 'unlisted') {
    // It goes on without the right. Only where the log ends it is not told, so it never says that it is level.
    const arrived = await until('the changes arrive', async () => (await subject.replicaRows('SELECT body FROM a_side WHERE id=3'))[0]?.[0] === 'round 3', 60_000).then(() => true, () => false)
    ctx.check('server:the-stream-needs-no-list-of-files', arrived)
    await statement(primary, "GRANT REPLICATION CLIENT ON *.* TO 'pintail'@'%'")
  }
  wrong.push(...await exact(subject, 'goes-on'))
  const again = await copied()
  const wait = (await subject.status()).replication.waiting_for_source
  const told = ctx.reports.filter(report => report.level === 'error').map(report => report.message)
  ctx.check('server:a-file-that-is-not-shown-stops-nothing', !wrong.length && !wait && !told.length, [...wrong, ...told, wait?.message ?? ''].join(' || '))
  ctx.check('server:a-file-that-is-not-shown-costs-no-copy', !again.length, again.join(' || '))
  await subject.prove()
})

/** The account may not ask where the log ends. The source still tells it which transactions it has, and a copy of one table is marked by those: rows written while it is made are there once. */
const endNotTold = (ctx: Context) => pair(ctx, async (subject, primary) => {
  await statement(primary, "REVOKE REPLICATION CLIENT ON *.* FROM 'pintail'@'%'")
  const names = (n: number) => `INSERT INTO k_notes VALUES(${n},'round ${n}')`
  await subject.sql(names(5))
  await subject.ask('/tables/k_notes/resync')
  for (let n = 6; n < 40; n++) { await subject.sql(names(n)); await Bun.sleep(50) }
  const count = async () => (await subject.replicaRows('SELECT COUNT(*),COUNT(DISTINCT n) FROM k_notes'))[0]?.join('/')
  const expected = (await subject.rows('SELECT COUNT(*),COUNT(DISTINCT n) FROM k_notes'))[0].join('/')
  const arrived = await until('the copy and what came after it', async () => await count() === expected, 60_000).then(() => true, () => false)
  const table = (await subject.status()).tables.find(table => table.name === 'k_notes')
  ctx.check('server:a-table-is-copied-without-the-end-of-the-log', arrived, `${await count().catch(String)} for ${expected}: ${JSON.stringify(table)}`)
  await statement(primary, "GRANT REPLICATION CLIENT ON *.* TO 'pintail'@'%'")
  const wrong = await exact(subject, 'told-again')
  ctx.check('server:and-is-right', !wrong.length, wrong.join(' || '))
  await subject.prove()
})

/** The source is killed while the commit hangs. Its log has the transaction, and it commits that as it starts; or it lost the end of the log, and gives the number to another: before the eyes of the mirror, or before it looks again. */
const killedInCommit = (lost: false | 'watched' | 'unseen', compressed = false) => async (ctx: Context) => {
  const source = new Source(true, compressed ? ['--binlog-transaction-compression=ON'] : [])
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seed()
      await subject.land()
      await subject.sql(plain(1))
      const wrong = await exact(subject, 'level')
      await ctx.restart()
      const copied = await copies(subject)
      const { writer, file, position } = await hang(subject, source, ctx)
      const before = await served(subject)
      await source.killServer()
      writer.destroy()
      if (lost === 'unseen') subject.proxy.cut()
      if (lost) await docker('run', '--rm', '--volumes-from', source.name, '--entrypoint', 'truncate', 'mysql:8.4', '-s', position, `/var/lib/mysql/${file}`)
      await source.startServer()
      await subject.follow(source)
      const kept = await value(source, `SELECT COUNT(*) FROM ${subject.schema}.a_side WHERE id=9100`)
      ctx.check('server:the-fixture-is-what-it-says', String(kept) === (lost ? '0' : '1'), `${kept} rows after the crash`)
      if (lost) {
        // The number the mirror has goes to another transaction.
        if (lost === 'unseen') { await subject.sql(plain(2)); subject.proxy.restore() }
        await asks(subject, 90_000)
        if (lost === 'watched') await subject.sql(plain(2))
        const { faults, message } = await standsStill(subject, 20)
        const wait = (await subject.status()).replication.waiting_for_source
        const early = await copied()
        ctx.check('server:a-lost-end-of-the-log-is-asked-about', wait?.needs_confirmation === true && /history is not the one it had/.test(message) && !faults.length && !early.length && (await served(subject)) === before, [...faults, ...early, message].join(' || '))
        await confirm(subject)
      } else {
        await subject.sql(plain(2))
        wrong.push(...await exact(subject, 'recovered', 90_000))
        await source.restartServer()
        await subject.follow(source)
        await subject.sql(plain(3))
      }
      wrong.push(...await exact(subject, 'after-the-crash', 90_000))
      const again = lost ? [] : await copied()
      const asked = ctx.reports.filter(report => report.level === 'error').map(report => report.message.slice(0, 200))
      ctx.check('server:the-right-rows-after-the-crash', !wrong.length && !again.length && (Boolean(lost) || !asked.length), [...wrong, ...again, ...lost ? [] : asked].join(' || '))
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
  { slug: 'server-commit-hangs', area: 'operator', long: true, collectReports: true, promise, run: ctx => hangs(ctx) },
  { slug: 'server-commit-hangs-unread', area: 'operator', long: true, collectReports: true, promise, run: ctx => hangs(ctx, true) },
  { slug: 'server-commit-hangs-and-purged', area: 'operator', long: true, collectReports: true, promise, run: hangsAndPurged },
  { slug: 'server-last-log-file-removed', area: 'operator', long: true, collectReports: true, promise, run: unseenFile('removed') },
  { slug: 'server-log-files-not-listed', area: 'operator', long: true, collectReports: true, promise, run: unseenFile('unlisted') },
  { slug: 'server-log-end-not-told', area: 'operator', long: true, promise, run: endNotTold },
  { slug: 'server-killed-in-a-commit', area: 'operator', long: true, collectReports: true, promise, run: killedInCommit(false) },
  { slug: 'server-killed-and-log-cut', area: 'operator', long: true, collectReports: true, promise, run: killedInCommit('watched') },
  { slug: 'server-killed-and-log-cut-unseen', area: 'operator', long: true, collectReports: true, promise, run: killedInCommit('unseen') },
  { slug: 'server-killed-in-a-compressed-commit', area: 'operator', long: true, collectReports: true, promise, run: killedInCommit(false, true) },
  { slug: 'server-different', area: 'operator', long: true, promise, run: ctx => different(ctx, 'rows') },
  { slug: 'server-different-no-tables', area: 'operator', long: true, promise, run: ctx => different(ctx, 'no-tables') },
  { slug: 'server-different-no-database', area: 'operator', promise, run: ctx => different(ctx, 'no-database') },
  { slug: 'server-emptied', area: 'operator', promise, run: emptied },
  { slug: 'server-reset', area: 'operator', long: true, promise, run: ctx => reset(ctx, true) },
  { slug: 'server-reset-unseen', area: 'operator', long: true, promise, run: ctx => reset(ctx, false) },
  { slug: 'server-different-polled', area: 'operator', long: true, promise, run: strangerPolled },
  { slug: 'server-copy-cut-short', area: 'operator', long: true, promise, run: cutShort },
  { slug: 'server-same-name', area: 'operator', long: true, promise, run: sameName },
  { slug: 'server-fence-kept', area: 'operator', promise, run: fenced },
  { slug: 'server-other-name', area: 'operator', long: true, promise, run: otherName },
  { slug: 'server-purged-while-opening', area: 'operator', promise, run: purgedWhileOpening },
  { slug: 'server-without-a-log', area: 'operator', promise, run: withoutALog },
  { slug: 'server-parted-by-a-proxy', area: 'operator', promise, run: parted },
  { slug: 'server-former-primary', area: 'operator', long: true, promise, run: former },
  { slug: 'server-restarted-by-file', area: 'operator', long: true, promise, run: ctx => restarted(ctx) },
  { slug: 'server-restarted-mariadb', area: 'operator', long: true, promise, run: ctx => restarted(ctx, 'mariadb:11.4') },
  { slug: 'server-restarted-often', area: 'operator', long: true, promise, run: ctx => restartedOften(ctx) },
  { slug: 'server-restarted-often-mariadb', area: 'operator', long: true, promise, run: ctx => restartedOften(ctx, 'mariadb:11.4') },
  { slug: 'server-polled-replicas', area: 'operator', long: true, promise, run: polledReplicas },
  { slug: 'server-same-data', area: 'operator', long: true, promise, run: sameData },
  { slug: 'server-any-host', area: 'operator', long: true, promise, run: anyHost },
  { slug: 'server-idle-rotation', area: 'operator', long: true, promise, run: idleRotation() },
  { slug: 'server-idle-rotation-mariadb', area: 'operator', long: true, promise, run: idleRotation('mariadb:11.4') },
  { slug: 'server-reset-and-rotated', area: 'operator', long: true, promise, run: ctx => reset(ctx, false, true) },
  { slug: 'server-reset-and-rotated-past', area: 'operator', long: true, promise, run: ctx => reset(ctx, false, 'past') },
  { slug: 'server-silent-after-a-purge', area: 'operator', long: true, promise, run: silent },
  { slug: 'server-balanced-by-turns', area: 'operator', long: true, promise, run: balanced(2, false) },
  { slug: 'server-balanced-three-by-turns', area: 'operator', long: true, promise, run: balanced(3, false) },
  { slug: 'server-balanced-at-random', area: 'operator', long: true, promise, run: balanced(2, true) },
  { slug: 'server-balanced-three-at-random', area: 'operator', long: true, promise, run: balanced(3, true) },
  { slug: 'server-balanced-small-pool', area: 'operator', long: true, promise, run: balanced(2, false, '?pool_min=1&pool_max=2') },
  { slug: 'server-failover-after-deletes', area: 'operator', long: true, promise, run: afterDeletes },
  ...(['own-file', 'own-file-then-named', 'same-file', 'through-off', 'then-started-over', 'while-running', 'long-while-running'] as const).map(how => (
    { slug: `server-nameless-${how}`, area: 'operator' as const, long: how !== 'own-file', promise, run: (ctx: Context) => nameless(ctx, how) })),
  { slug: 'server-mode-on-permissive', area: 'operator', promise, run: ctx => waitsForMode(ctx, 'ON_PERMISSIVE') },
  { slug: 'server-mode-off-permissive', area: 'operator', promise, run: ctx => waitsForMode(ctx, 'OFF_PERMISSIVE') },
  { slug: 'server-mode-off', area: 'operator', promise, run: ctx => waitsForMode(ctx, 'OFF') },
  { slug: 'server-mode-added-meanwhile', area: 'operator', promise, run: addedInMode },
  { slug: 'server-mode-then-failover', area: 'operator', promise, run: modeThenFailover },
  { slug: 'server-mode-back-then-cut', area: 'operator', promise, run: ctx => waitEndsBadly(ctx, 'cut') },
  { slug: 'server-mode-back-and-down', area: 'operator', promise, run: ctx => waitEndsBadly(ctx, 'mode') },
  { slug: 'server-mode-in-turn', area: 'operator', promise, run: modeInTurn },
  { slug: 'renumbered-binlogs-quiet-table', area: 'operator', long: true, promise: 'crates/pintail-cdc/src/fence.rs: a fence goes once the checkpoint has passed it', run: quietAcrossAFailover },
  { slug: 'server-nameless-after-a-switch', area: 'operator', long: true, promise, run: namelessAfterASwitch },
  { slug: 'server-at-rest-followed', area: 'operator', promise, run: ctx => atRest(ctx, 'followed') },
  { slug: 'server-purged-between-cycles', area: 'operator', promise, run: ctx => purgedBetweenCycles(ctx, 'at-rest') },
  { slug: 'server-purged-between-cycles-written', area: 'operator', promise, run: ctx => purgedBetweenCycles(ctx, 'written-after') },
  { slug: 'server-purged-between-cycles-unread', area: 'operator', promise, run: ctx => purgedBetweenCycles(ctx, 'unread') },
  { slug: 'server-at-rest-stopped', area: 'operator', long: true, promise, run: ctx => atRest(ctx, 'stopped') },
  { slug: 'server-replica-lost-writes', area: 'operator', long: true, promise, run: lost },
  { slug: 'server-tables-back-after-another', area: 'operator', promise, run: ctx => backAgain(ctx, 'server') },
  { slug: 'server-tables-back-after-purges', area: 'operator', promise, run: ctx => backAgain(ctx, 'purges') },
  { slug: 'server-tables-back-after-a-drop', area: 'operator', promise, run: ctx => backAgain(ctx, 'drop') },
  { slug: 'server-other-by-file', area: 'operator', promise, run: ctx => byPosition(ctx) },
  { slug: 'server-other-mariadb', area: 'operator', long: true, promise, run: ctx => byPosition(ctx, 'mariadb:11.4') },
  ...!process.env.PINTAIL_RECOVERY_EARLIER ? [] : [
    { slug: 'server-up-at-rest', area: 'operator' as const, earlier: true, long: true, promise, run: (ctx: Context) => atRest(ctx, 'earlier') },
    { slug: 'server-up-looks-at-the-log-in-two-cases', area: 'operator' as const, earlier: true, long: true, promise, run: looksAtTheLogInTwoCases },
    { slug: 'server-up-ordinary', area: 'operator' as const, earlier: true, long: true, promise, run: ordinaryUpgrade },
    { slug: 'server-up-after-deletes', area: 'operator' as const, earlier: true, long: true, promise, run: deletesThenUp },
    { slug: 'server-back-and-up', area: 'operator' as const, long: true, promise, run: goneBackAndUp },
    { slug: 'server-back-with-a-mark', area: 'operator' as const, long: true, promise, run: goneBackWithAMark },
    { slug: 'server-back-and-up-polled', area: 'operator' as const, long: true, promise, run: polledBackAndUp },
  ],
]
