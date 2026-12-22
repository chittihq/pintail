import { until, type Context, type Scenario } from '../harness'
import { Subject, withSubject } from '../subject'

const promise = 'crates/pintail-cdc/src/lib.rs: a dropped database sets aside its tables by their own names, and only its own'

/** One name has capitals; one table has no key, so that a row applied twice shows. */
const mixed = (origin: string) => `${Subject.small('A_Caps', 60, origin)} CREATE TABLE k_notes(n INT, body VARCHAR(16)); INSERT INTO k_notes VALUES(1,'${origin}'),(2,'${origin}'),(2,'${origin}');`

/** The text of each DROP of a database in the current log, as the server wrote it. */
async function dropsInTheLog(subject: Subject) {
  const [[file]] = await subject.rows('SHOW BINARY LOG STATUS')
  return (await subject.rows(`SHOW BINLOG EVENTS IN '${file}'`)).map(row => row[5]).filter(text => /drop\s*(database|schema)/i.test(text) && text.toLowerCase().includes(subject.schema.slice(0, -1))).map(text => text.replace(/ \/\* xid.*/, '').replaceAll('\n', '\\n'))
}

/** Whether any table was copied, or set aside, since `known`. */
async function untouched(subject: Subject, known: Set<string>) {
  const runs = (await subject.activity()).filter(r => !known.has(r.id) && /snapshot/.test(r.kind)).map(r => `${r.kind} ${r.status}`)
  const aside = (await subject.status()).tables.filter(t => t.state !== 'streaming').map(t => `${t.name} ${t.state}`)
  return [...runs, ...aside]
}

/**
 * Other databases of the server are dropped and created in the backlog. Their
 * names begin like the mirrored one, or it begins like theirs, and they hold
 * tables of the same names. Nothing of the mirrored database changes.
 */
async function neighbours(ctx: Context, down: boolean, twin = false) {
  const subject = new Subject(ctx, 'int', 'cdc')
  const own = subject.schema
  // On a server that tells the case of a name apart, as MySQL on Linux does, the twin is another database.
  const others = twin ? [own.toUpperCase()] : [`${own}2`, `${own}_old`, own.slice(0, -1), `${own}-x`, `x_${own}`]
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.sql(mixed('seed'))
    await subject.land()
    for (const other of others) ctx.additionalSchemas.add(other)
    const known = new Set((await subject.activity()).map(r => r.id))
    if (down) await ctx.stop()
    for (const [i, other] of others.entries()) {
      const name = `\`${other}\``
      // The session stands in the mirrored database for one half, in the other for the rest.
      await subject.sql(`CREATE DATABASE ${name}; CREATE TABLE ${name}.a_side LIKE a_side; INSERT INTO ${name}.a_side VALUES(${9000 + i},1,'other');
        USE ${name}; ${mixed('other')} CREATE TABLE m_subject(id BIGINT PRIMARY KEY); INSERT INTO m_subject VALUES(${i}); TRUNCATE TABLE a_side; DROP TABLE k_notes; ALTER TABLE A_Caps ADD COLUMN extra INT; USE \`${own}\`;
        INSERT INTO a_side VALUES(${8000 + i},1,'own'); INSERT INTO A_Caps VALUES(${8000 + i},1,'own'); INSERT INTO k_notes VALUES(${10 + i},'own');
DROP DATABASE ${name};
        INSERT INTO a_side VALUES(${8100 + i},1,'own')`)
      // Every spelling for every name: how a name is cut out of a statement depends on both.
      const plain = /^\w+$/.test(other) ? [`DROP DATABASE ${other}`, `DROP DATABASE IF EXISTS ${other}`] : []
      for (const drop of [...plain, `drop schema if exists ${name}`, `/* gone */ DROP DATABASE IF EXISTS ${name}`, `DROP DATABASE${name}`, `DROP DATABASE\n${name}`])
        await subject.sql(`CREATE DATABASE ${name}; ${drop}`)
      await subject.sql(`CREATE DATABASE ${name}; USE ${name}; DROP DATABASE ${name}; USE \`${own}\``)
    }
    const logged = await dropsInTheLog(subject)
    subject.notes.push(`logged: ${logged.join(' | ')}`)
    ctx.check('database:the-log-has-every-drop', logged.length >= others.length * 6, `${logged.length}: ${logged.join(' | ')}`)
    if (down) await ctx.start()
    let stood = ''
    await subject.sql("INSERT INTO a_side VALUES(8999,1,'last')")
    await until('the stream has passed all of it', async () => (await subject.replicaRows('SELECT id FROM a_side WHERE id=8999')).length === 1, 60_000).catch(error => { stood = String(error) })
    const touched = [...await untouched(subject, known), ...(stood ? [stood] : [])]
    const foreign = await subject.replicaRows('SELECT id,body FROM a_side WHERE id BETWEEN 9000 AND 9010').then(rows => rows.map(row => row.join(' ')), error => [String(error).slice(0, 120)])
    if (foreign.length) touched.push(`a_side holds rows of another database: ${foreign.join(', ')}`)
    if (twin && touched.length) {
      // Known to fail until 0.1.9 (docs/limitations.md). Says what puts it right.
      await subject.ask('/snapshot', { force: true })
      const left = await subject.settle('after-a-forced-copy', 60_000)
      touched.push(`after a forced copy: ${left.length ? left.map(w => `${w.table} ${w.reads}`).join(', ') : 'every table exact and live'}`)
    }
    ctx.check('database:another-one-changes-nothing', touched.length === 0, touched.join(', ') || `${others.length} other databases dropped`)
    await subject.prove()
  })
}

/**
 * Rows only: two databases whose names differ in case alone hold the same
 * tables, and both are written to. Known to fail until 0.1.9: the stream takes
 * one for the other (docs/limitations.md). What a resync does is noted first.
 */
async function twinRows(ctx: Context) {
  const subject = new Subject(ctx, 'int', 'cdc')
  const twin = `\`${subject.schema.toUpperCase()}\``
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.sql(mixed('seed'))
    ctx.additionalSchemas.add(subject.schema.toUpperCase())
    await subject.sql(`CREATE DATABASE ${twin}; CREATE TABLE ${twin}.a_side LIKE a_side; CREATE TABLE ${twin}.k_notes LIKE k_notes`)
    await subject.land()
    await subject.sql(`INSERT INTO ${twin}.a_side VALUES(9000,1,'other'),(5,1,'other'); INSERT INTO ${twin}.k_notes VALUES(9,'other'); DELETE FROM ${twin}.a_side WHERE id=5; INSERT INTO a_side VALUES(8999,1,'last')`)
    await until('the stream has passed all of it', async () => (await subject.replicaRows('SELECT id FROM a_side WHERE id=8999')).length === 1, 60_000)
    const wrong = async () => (await subject.compare()).wrong.map(w => w.table).join(', ') || 'none'
    const first = await wrong()
    for (const table of ['a_side', 'k_notes']) {
      const known = new Set((await subject.activity()).map(r => r.id))
      await subject.ask(`/tables/${table}/resync`)
      await until(`${table} is copied`, async () => (await subject.activity()).some(r => !known.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000)
    }
    await Bun.sleep(5_000)
    const repaired = await wrong()
    await subject.sql(`INSERT INTO ${twin}.k_notes VALUES(10,'other'); INSERT INTO a_side VALUES(8998,1,'last')`)
    await until('the stream has passed it', async () => (await subject.replicaRows('SELECT id FROM a_side WHERE id=8998')).length === 1, 60_000)
    const told = `wrong after the other database was written to: ${first}; after a resync: ${repaired}; after the next write there: ${await wrong()}`
    subject.notes.push(told)
    ctx.check('database:a-twin-by-case-is-another-database', first === 'none', told)
    await subject.prove(20_000)
  })
}

/** The mirrored database is dropped and made again: other rows under the same names, one table with another shape, one left out. */
const anew = (own: string) => `DROP DATABASE \`${own}\`; CREATE DATABASE \`${own}\`; USE \`${own}\`; ${mixed('anew')} ${Subject.small('a_side', 30, 'anew')}
  CREATE TABLE z_tail(id BIGINT PRIMARY KEY, body VARCHAR(40), added INT); INSERT INTO z_tail VALUES(1,'anew',5);`

async function madeAgain(ctx: Context, how: 'down' | 'live' | 'copied-ahead' | 'in-two-cycles') {
  const subject = new Subject(ctx, 'int', 'cdc')
  const own = subject.schema
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.sql(mixed('seed'))
    await subject.land()
    const after = `${subject.createSubject('anew')} INSERT INTO A_Caps VALUES(900,1,'later'); DELETE FROM A_Caps WHERE id=1; INSERT INTO k_notes VALUES(3,'later'); UPDATE a_side SET body='later' WHERE id=2;`
    if (how === 'down') {
      await ctx.stop()
      await subject.sql(anew(own) + after)
      await ctx.start()
    } else if (how === 'live') {
      await subject.sql(`DROP DATABASE \`${own}\``)
      await Bun.sleep(12_000)
      const status = await subject.status()
      subject.notes.push(`12 s after the DROP: database ${status.state}, ${status.tables.map(t => `${t.name} ${t.state}`).join(', ')}, caught_up=${status.replication.caught_up}`)
      ctx.check('database:not-caught-up-while-it-is-gone', !status.replication.caught_up || status.tables.every(t => t.state !== 'streaming'), subject.notes.at(-1))
      await subject.sql(anew(own).replace(/^DROP DATABASE [^;]*; /, '') + after)
    } else if (how === 'in-two-cycles') {
      // Empty for a while: the stream reads the DROP in one cycle, and the tables made again in a later one.
      await subject.sql(`DROP DATABASE \`${own}\`; CREATE DATABASE \`${own}\`; USE \`${own}\`; CREATE TABLE only_mark(id BIGINT PRIMARY KEY); INSERT INTO only_mark VALUES(1)`)
      await until('the stream has passed the DROP', async () => (await subject.replicaRows('SELECT id FROM only_mark')).length === 1, 60_000)
      const live = (await subject.status()).tables.filter(t => t.name !== 'only_mark' && t.state === 'streaming').map(t => t.name)
      ctx.check('database:no-dropped-table-is-live', live.length === 0, `live after the DROP: ${live.join(', ') || 'none'}`)
      await subject.sql(anew(own).replace(/^DROP DATABASE [^;]*; CREATE DATABASE [^;]*; /, '') + after)
    } else {
      let release = () => {}
      subject.proxy.streamGate = new Promise<void>(resolve => { release = resolve })
      try {
        await until('the stream stands still', async () => subject.proxy.heldStreams > 0, 30_000)
        await subject.sql(anew(own))
        // These hold what was made again before the stream has read the DROP.
        for (const table of ['A_Caps', 'k_notes']) {
          const known = new Set((await subject.activity()).map(r => r.id))
          await subject.ask(`/tables/${table}/resync`)
          await until(`${table} is copied`, async () => (await subject.activity()).some(r => !known.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000)
        }
        await subject.sql(after)
      } finally { subject.proxy.streamGate = undefined; release() }
    }
    await subject.prove(120_000)
  })
}

export const databaseScenarios: Scenario[] = [
  { slug: 'database-neighbours-in-the-backlog', area: 'operator', promise, run: ctx => neighbours(ctx, true) },
  { slug: 'database-neighbours-live', area: 'operator', long: true, promise, run: ctx => neighbours(ctx, false) },
  { slug: 'database-twin-by-case', area: 'operator', long: true, promise, run: ctx => neighbours(ctx, true, true) },
  { slug: 'database-twin-by-case-rows', area: 'operator', long: true, promise, run: twinRows },
  { slug: 'database-made-again-in-the-backlog', area: 'operator', promise, run: ctx => madeAgain(ctx, 'down') },
  { slug: 'database-made-again-live', area: 'operator', long: true, promise, run: ctx => madeAgain(ctx, 'live') },
  { slug: 'database-made-again-in-two-cycles', area: 'operator', promise, run: ctx => madeAgain(ctx, 'in-two-cycles') },
  { slug: 'database-made-again-copied-ahead', area: 'operator', long: true, promise, run: ctx => madeAgain(ctx, 'copied-ahead') },
]
