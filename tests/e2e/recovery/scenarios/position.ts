import mysql from 'mysql2/promise'
import { until, type Context, type Scenario } from '../harness'
import { Subject, withSubject, type Key } from '../subject'

const promise = 'crates/pintail-cdc/src/lib.rs: what a table\'s own copy already holds is not applied again, and nothing later is left out'

/** A row in the subject whose sequence number says when it was written. */
const rows = (table: string, from: number, count: number) =>
  `INSERT INTO ${table}(id,seq,body,amount) VALUES ${Array.from({ length: count }, (_, i) => `(${from + i},${from + i},'live',1)`).join(',')}`

/**
 * The stream stands still while `before` changes the source, one table is
 * copied from what that left, and `after` changes the source once more. Then
 * the stream reads all of it. No process restarts.
 */
async function behindTheStream(ctx: Context, key: Key, before: string, after: string | ((subject: Subject) => Promise<void>), prepare = '', then?: (subject: Subject) => Promise<void>) {
  const subject = new Subject(ctx, key, 'cdc')
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    if (prepare) await subject.sql(prepare)
    await subject.land()
    let release = () => {}
    subject.proxy.streamGate = new Promise<void>(resolve => { release = resolve })
    try {
      await until('the stream stands still', async () => subject.proxy.heldStreams > 0, 30_000)
      await subject.sql(before)
      const known = new Set((await subject.activity()).map(r => r.id))
      await subject.ask('/tables/m_subject/resync')
      await until('the table is copied', async () => (await subject.activity()).some(r => !known.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000)
      await (typeof after === 'string' ? subject.sql(after) : after(subject))
    } finally { subject.proxy.streamGate = undefined; release() }
    await then?.(subject)
    await subject.prove()
  })
}

/** Takes everything the held stream has not read out of the source's log. */
const purge = async (subject: Subject) => {
  await subject.sql('FLUSH BINARY LOGS; FLUSH BINARY LOGS')
  const [[file]] = await subject.rows('SHOW BINARY LOG STATUS')
  await subject.sql(`PURGE BINARY LOGS TO '${file}'`)
}
const probe = (subject: Subject) => subject.api(`${subject.path}/probe`)
/** Two whole tables that get new names, one without a key, and a third whose name can be given away. */
const named = `CREATE TABLE k_notes(n INT, body VARCHAR(16)); INSERT INTO k_notes VALUES(1,'a'),(2,'b'),(2,'b');
  ${Subject.small('a_spare', 40, 'spare')}`
const rename = 'RENAME TABLE b_doomed TO b_moved, k_notes TO k_moved'
const intoMoved = "INSERT INTO b_moved VALUES(900,1,'moved'); DELETE FROM b_moved WHERE id=1; INSERT INTO k_moved VALUES(3,'c')"
/** What ends it, if a table the source has dropped still reads as live once the stream has passed the DROP. */
async function whatEndsIt(ctx: Context, subject: Subject) {
  const reads = async () => { const now = await subject.status(); return `${now.tables.find(t => t.name === 'b_doomed')?.state ?? 'absent'}, caught_up=${now.replication.caught_up}` }
  const passed = async (seq: number) => {
    await subject.sql(`INSERT INTO a_side VALUES(${seq},${seq},'mark')`)
    await until('the stream goes on', async () => (await subject.replicaRows(`SELECT id FROM a_side WHERE id=${seq}`)).length === 1, 60_000)
  }
  const states: string[] = []
  const note = async (when: string) => { states.push(`${when}: ${await reads()}`) }
  await passed(7001); await note('after the DROP')
  await Bun.sleep(30_000); await note('30 s and several reconciliations later')
  await ctx.restart(); await passed(7002); await Bun.sleep(15_000); await note('after a restart')
  await subject.api(`${subject.path}/probe`); await passed(7003); await Bun.sleep(15_000); await note('after a probe')
  await subject.ask('/snapshot', { force: true }); await passed(7004); await Bun.sleep(15_000); await note('after a forced copy')
  subject.notes.push(...states)
  ctx.check('fence:a-dropped-table-is-retired', !/^(streaming|polling)/.test(states[0].split(': ')[1]), states.join('; '))
}
const again = (columns = 'body VARCHAR(40)', value = "'again'") => `CREATE TABLE b_doomed(id BIGINT PRIMARY KEY, seq BIGINT NOT NULL, ${columns});
  INSERT INTO b_doomed VALUES(1,1,${value}),(2,1,${value}),(500,1,${value})`

/** A quiet table keeps the fence of its last copy; then the source numbers its logs from one again. */
async function renumbered(ctx: Context, key: Key, forced: boolean) {
  const subject = new Subject(ctx, key, 'cdc')
  await withSubject(ctx, subject, async () => {
    await ctx.stopChurn()
    await subject.seed()
    await subject.sql(Array.from({ length: 6 }, () => 'FLUSH BINARY LOGS').join(';'))
    await subject.land()
    await subject.ask('/tables/m_subject/resync')
    await until('the copy landed', async () => (await subject.activity()).some(r => r.kind === 'resnapshot' && r.status === 'completed'), 60_000)
    await subject.sql("INSERT INTO a_side VALUES(5000,1,'before')")
    const wrong = await subject.settle('before-renumbering')
    if (wrong.length) throw new Error(`before the renumbering: ${JSON.stringify(wrong)}`)
    const [[old]] = await subject.rows('SHOW BINARY LOG STATUS')
    await ctx.stop()
    const [[executed]] = await subject.rows('SELECT @@GLOBAL.gtid_executed')
    await subject.sql(`RESET BINARY LOGS AND GTIDS; SET GLOBAL gtid_purged = ${mysql.escape(executed)}`)
    const [[now]] = await subject.rows('SHOW BINARY LOG STATUS')
    ctx.check('fence:logs-are-renumbered', now < old, `${old} to ${now}`)
    await ctx.start()
    if (forced) {
      // The rows below have to come by the stream, not with the copy.
      await subject.ask('/snapshot', { force: true })
      const again = await subject.settle('copied-again')
      if (again.length) throw new Error(`the forced copy: ${JSON.stringify(again)}`)
    }
    await subject.sql(rows('m_subject', 300_001, 50))
    await subject.sql("UPDATE m_subject SET body='renumbered' WHERE id=300001; INSERT INTO a_side VALUES(5001,2,'after')")
    await ctx.startChurn()
    await subject.prove()
  })
}

const twin = 'CREATE TABLE m_twin LIKE m_subject; INSERT INTO m_twin SELECT * FROM m_subject WHERE id BETWEEN 1 AND 500'
const each = (slug: string, run: (ctx: Context, key: Key) => Promise<void>, keys: readonly Key[] = ['int', 'nokey']): Scenario[] =>
  keys.map(key => ({ slug: `${slug}-${key}`, area: 'operator', promise, run: ctx => run(ctx, key) }))

const all: Scenario[] = [
  ...each('fence-truncate', (ctx, key) => behindTheStream(ctx, key,
    `${rows('m_subject', 300_001, 20)}; TRUNCATE TABLE m_subject; ${rows('m_subject', 300_101, 30)}`, rows('m_subject', 300_201, 10))),
  ...each('fence-rename-reuse', (ctx, key) => behindTheStream(ctx, key, rows('m_subject', 300_001, 20),
    `${rows('m_subject', 300_101, 10)}; RENAME TABLE m_subject TO m_moved; ${rows('m_moved', 300_201, 10)};
     CREATE TABLE m_subject LIKE m_moved; ${rows('m_subject', 300_301, 10)}`), ['nokey']),
  ...each('fence-swap-before', (ctx, key) => behindTheStream(ctx, key,
    `${rows('m_subject', 300_001, 20)}; ${rows('m_twin', 310_001, 20)}; RENAME TABLE m_subject TO m_tmp, m_twin TO m_subject, m_tmp TO m_twin;
     ${rows('m_subject', 320_001, 20)}; ${rows('m_twin', 330_001, 20)}`, `${rows('m_subject', 340_001, 10)}; ${rows('m_twin', 350_001, 10)}`, twin)),
  ...each('fence-swap-after', (ctx, key) => behindTheStream(ctx, key, `${rows('m_subject', 300_001, 20)}; ${rows('m_twin', 310_001, 20)}`,
    `RENAME TABLE m_subject TO m_tmp, m_twin TO m_subject, m_tmp TO m_twin; ${rows('m_subject', 340_001, 10)}; ${rows('m_twin', 350_001, 10)}`, twin), ['nokey']),
  // The copy of one table probes the source, which no longer lists the other.
  ...each('fence-drop-another', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', rows('m_subject', 300_001, 10)), ['int']),
  ...each('fence-drop-what-ends-it', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', 'DO 0', '', subject => whatEndsIt(ctx, subject)), ['int']),
  // The name comes back: before the stream has read the DROP, and long after.
  ...each('fence-drop-recreate', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', `${again()}; UPDATE b_doomed SET body='later' WHERE id=2`), ['int']),
  ...each('fence-drop-recreate-other', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', `${again('price INT, label VARCHAR(8)', "5,'x'")}; UPDATE b_doomed SET price=7 WHERE id=2`), ['int']),
  // The DROP is gone from the log before the stream reads it; so is the new CREATE, or it comes after.
  ...each('fence-drop-purged', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', purge), ['int']),
  ...each('fence-drop-purged-recreate', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', async subject => { await subject.sql(again()); await purge(subject) }), ['int']),
  ...each('fence-drop-recreate-after-purge', (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', async subject => { await purge(subject); await subject.sql(again()) }), ['int']),
  ...each('fence-drop-recreate-before-copy', (ctx, key) => behindTheStream(ctx, key, `DROP TABLE b_doomed; ${again()}`, "UPDATE b_doomed SET body='later' WHERE id=2; DELETE FROM b_doomed WHERE id=1"), ['int']),
  ...(['same', 'other'] as const).flatMap(shape => each(`fence-drop-recreate-late-${shape}`, (ctx, key) => behindTheStream(ctx, key, 'DROP TABLE b_doomed', 'DO 0', '', async subject => {
    await subject.sql("INSERT INTO a_side VALUES(7001,7001,'mark')")
    await until('the stream has passed the DROP', async () => (await subject.replicaRows('SELECT id FROM a_side WHERE id=7001')).length === 1, 60_000)
    await Bun.sleep(5_000)
    await subject.sql(`${shape === 'same' ? again() : again('price INT, label VARCHAR(8)', "5,'x'")}`)
    await Bun.sleep(5_000)
    await subject.sql(`UPDATE b_doomed SET seq=2 WHERE id=2; DELETE FROM b_doomed WHERE id=1; INSERT INTO b_doomed VALUES(600,3,${shape === 'same' ? "'live'" : "6,'y'"})`)
  }), ['int'])),
  // A copy and a probe know the new names before the stream has read the RENAME.
  ...each('fence-rename-known-early', (ctx, key) => behindTheStream(ctx, key, rename, async subject => { await probe(subject); await subject.sql(intoMoved) }, named), ['int']),
  ...each('fence-rename-then-drop', (ctx, key) => behindTheStream(ctx, key, rename, async subject => {
    await probe(subject)
    await subject.sql(`${intoMoved}; DROP TABLE b_moved, k_moved; RENAME TABLE a_spare TO b_moved; INSERT INTO b_moved VALUES(901,1,'given')`)
  }, named), ['int']),
  ...each('fence-rename-then-drop-late', (ctx, key) => behindTheStream(ctx, key, rename, async subject => { await probe(subject); await subject.sql(intoMoved) }, named, async subject => {
    await until('the stream has passed the RENAME', async () => (await subject.replicaRows('SELECT id FROM b_moved WHERE id=900')).length === 1, 60_000)
    await subject.sql(`DROP TABLE b_moved, k_moved; RENAME TABLE a_spare TO b_moved; INSERT INTO b_moved VALUES(901,1,'given')`)
  }), ['int']),
  ...each('fence-renumbered', (ctx, key) => renumbered(ctx, key, false)),
  ...each('fence-renumbered-forced', (ctx, key) => renumbered(ctx, key, true), ['int']),
]

/** One of each kind that found a fault; the other key and the neighbours need `--long`. */
const stage = ['fence-truncate-int', 'fence-swap-before-nokey', 'fence-renumbered-int', 'fence-drop-another-int', 'fence-drop-recreate-int',
  'fence-drop-recreate-late-same-int', 'fence-rename-known-early-int']
export const positionScenarios = all.map(scenario => ({ ...scenario, long: !stage.includes(scenario.slug) }))
