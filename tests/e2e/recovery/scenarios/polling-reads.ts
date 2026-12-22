import { until, type Context, type Scenario } from '../harness'
import { SEEDED, Subject, withSubject } from '../subject'

const promise = 'crates/pintail-poll/src/lib.rs: what a polled table answers while a cycle works on it'
const live = (state?: string) => state === 'polling'

/**
 * A keyless table that changed is replaced as a whole: does a reader ever see
 * it without its rows? Known to fail until 0.1.9: it is emptied and filled
 * again under the reader (docs/limitations.md).
 */
async function replaced(ctx: Context) {
  const subject = new Subject(ctx, 'nokey', 'polling')
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.land()
    const windows: number[] = []
    let least = SEEDED
    for (let round = 1; round <= 5; round++) {
      await subject.sql(`INSERT INTO m_subject(id,seq,body,amount) VALUES(${200_000 + round},${round},'live',1)`)
      let since = 0, last = 0, there = false
      const deadline = Date.now() + 30_000
      while (!there && Date.now() < deadline) {
        const [[rows, arrived]] = await subject.replicaRows(`SELECT COUNT(*),COALESCE(SUM(seq=${round}),0) FROM m_subject`)
        if (Number(rows) < SEEDED) { since ||= performance.now(); last = performance.now(); least = Math.min(least, Number(rows)) }
        there = Number(arrived) > 0
      }
      windows.push(Math.round(last - since))
      if (!there) throw new Error('a polled row did not arrive')
    }
    const state = (await subject.status()).tables.find(t => t.name === 'm_subject')?.state
    ctx.check('polling:never-read-half-replaced', least >= SEEDED, `as few as ${least} of ${SEEDED} rows, for ${windows.join(', ')} ms in five changes, while the table reads ${state}`)
  })
}

/** A table dropped at the source: how long does the mirror call it live, and does a probe tell it? */
async function dropped(ctx: Context, resync: boolean) {
  const subject = new Subject(ctx, 'int', 'polling')
  await withSubject(ctx, subject, async () => {
    await subject.seed()
    await subject.land()
    if (resync) {
      // The copy of another table probes the source after the drop and before
      // any poll does: no poll asks for the table again.
      let held = false, release = () => {}
      const gate = new Promise<void>(resolve => { release = resolve })
      subject.proxy.onExecute = sql => { if (held || !/REFERENTIAL_CONSTRAINTS/i.test(sql)) return 'forward'; held = true; return gate }
      await subject.ask('/tables/a_side/resync')
      await until('the copy probes', async () => held)
      await subject.sql('DROP TABLE b_doomed')
      release()
    } else await subject.sql('DROP TABLE b_doomed')
    subject.startWriting('ins')
    const reads = async () => (await subject.status()).tables.find(t => t.name === 'b_doomed')?.state
    // A dozen scheduled reconciliations.
    let noticed = true
    const started = Date.now()
    await until('the drop is noticed', async () => !live(await reads()), 60_000).catch(() => { noticed = false })
    const alone = noticed ? `noticed after ${Date.now() - started} ms` : `still ${await reads()} after 60 s, caught_up=${(await subject.status()).replication.caught_up}`
    // The tables on either side of it, in the order a cycle takes them, follow
    // the source on; and the dropped one does not come back.
    const goesOn = async (when: string) => {
      const start = subject.written
      let reached: number[] = []
      await until('the others are polled', async () => {
        reached = await Promise.all(['a_side', 'm_subject', 'z_tail'].map(async table => Number((await subject.replicaRows(`SELECT COALESCE(MAX(seq),0) FROM ${table}`))[0][0])))
        return reached.every(seq => seq >= start)
      }, 30_000).catch(() => {})
      const state = await reads()
      const told = `${when}: a_side, m_subject, z_tail at transaction ${reached.join(', ')}, wanted ${start}; the dropped table reads ${state ?? 'absent'}`
      subject.notes.push(told)
      ctx.check(`polling:the-other-tables-go-on:${when.replaceAll(' ', '-')}`, reached.length === 3 && reached.every(seq => seq >= start), told)
      ctx.check(`polling:a-dropped-table-is-not-live:${when.replaceAll(' ', '-')}`, !live(state), `${told}; ${alone}`)
    }
    await goesOn('by itself')
    await subject.api(`${subject.path}/probe`)
    await Bun.sleep(5_000); await goesOn('after a probe')
    await subject.ask('/tables/a_side/resync')
    await Bun.sleep(5_000); await goesOn('after a resync')
    await ctx.restart()
    await Bun.sleep(5_000); await goesOn('after a restart')
    // The name comes back with other rows: the next reconciliation takes it up, without an operator.
    await subject.sql("CREATE TABLE b_doomed(id BIGINT PRIMARY KEY, seq BIGINT NOT NULL, body VARCHAR(40)); INSERT INTO b_doomed VALUES(1,1,'again'),(500,1,'again')")
    const back = Date.now()
    let held = 'nothing'
    const taken = async () => {
      held = await subject.replicaRows('SELECT id,body FROM b_doomed ORDER BY id').then(rows => rows.map(row => row.join(' ')).join(), error => String(error).slice(0, 120))
      return live(await reads()) && held === '1 again,500 again'
    }
    await until('the table is taken back', taken, 60_000).catch(() => {})
    const whileWriting = await taken()
    let told = `${whileWriting ? 'taken back' : 'not taken back'} after ${Date.now() - back} ms while every other table changes; holds ${held}; reads ${await reads()}`
    if (!whileWriting) {
      // Says whether it is the writing that keeps it out.
      await subject.stopWriting()
      const quiet = Date.now()
      await until('the table is taken back once the source is quiet', taken, 30_000).catch(() => {})
      told += `; ${await taken() ? 'taken back' : 'still not'} ${Date.now() - quiet} ms after the writing stopped`
    }
    ctx.check('polling:created-again-is-mirrored', whileWriting, told)
    await subject.sql("UPDATE b_doomed SET body='later' WHERE id=500")
    await until('and is followed', async () => (await subject.replicaRows('SELECT body FROM b_doomed WHERE id=500'))[0]?.[0] === 'later', 30_000)
    await subject.stopWriting()
  })
}

/**
 * Every table changes in every cycle, and rows are deleted meanwhile. Only a
 * reconciliation finds what is gone from a table that is read by its cursor.
 * With `replacing`, a row there is also deleted and made again under its
 * unique value each time, which a poll repairs without comparing the rest.
 * Known to fail until 0.1.9: that repair counts as the reconciliation, so none
 * comes due and the deleted rows stay (docs/limitations.md).
 */
async function deletedWhileBusy(ctx: Context, replacing: boolean) {
  const subject = new Subject(ctx, 'int', 'polling')
  await withSubject(ctx, subject, async () => {
    await subject.seedWith(`CREATE TABLE k_keyed(id BIGINT PRIMARY KEY, n BIGINT NOT NULL);
      CREATE TABLE t_cursor(id BIGINT PRIMARY KEY, code VARCHAR(20) NOT NULL UNIQUE, n BIGINT NOT NULL, updated_at DATETIME(6) NOT NULL);
      INSERT INTO k_keyed WITH RECURSIVE i(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM i WHERE i<500) SELECT i,0 FROM i;
      INSERT INTO t_cursor SELECT id,CONCAT('c',id),0,NOW(6) FROM k_keyed; INSERT INTO t_cursor VALUES(1000,'again',0,NOW(6))`)
    await subject.connectDatabase()
    await subject.ask('/snapshot', { force: false })
    await until('the first copy landed', async () => (await subject.status()).state === 'polling', 60_000)
    let writing = true, round = 0
    const writer = (async () => {
      while (writing) {
        round++
        await subject.sql(`START TRANSACTION; UPDATE k_keyed SET n=${round} WHERE id=1; UPDATE t_cursor SET n=${round},updated_at=NOW(6) WHERE id=1;
          ${replacing ? `DELETE FROM t_cursor WHERE id=${999 + round}; INSERT INTO t_cursor VALUES(${1000 + round},'again',${round},NOW(6));` : ''} COMMIT`)
        await Bun.sleep(200)
      }
    })()
    writer.catch(() => {})
    const gone = '(100,200,300)'
    const left = async (table: string) => (await subject.replicaRows(`SELECT id FROM ${table} WHERE id IN ${gone} ORDER BY id`)).length
    try {
      await Bun.sleep(10_000)
      // A connection of its own: the writer's is inside a transaction now and then.
      const other = await subject.source.connect(subject.schema)
      await other.query(`DELETE FROM k_keyed WHERE id IN ${gone}`); await other.query(`DELETE FROM t_cursor WHERE id IN ${gone}`)
      other.destroy()
      const started = Date.now()
      const told: string[] = []
      let kept = 0
      for (const table of ['k_keyed', 't_cursor']) {
        await until(`the deleted rows left ${table}`, async () => await left(table) === 0, Math.max(1_000, 60_000 - (Date.now() - started))).catch(() => {})
        const rows = await left(table)
        kept += rows
        told.push(`${table} ${rows ? `keeps ${rows} of 3 deleted rows` : 'lost its 3 deleted rows'} after ${Date.now() - started} ms`)
      }
      // One reading says nothing about a minute.
      const readings: string[] = []
      for (let second = 0; kept && second < 60; second++) {
        const { state, replication, tables } = await subject.status()
        readings.push(`${state}/${tables.find(t => t.name === 't_cursor')?.state}/caught_up=${replication?.caught_up}${await left('t_cursor') ? '' : '/rows gone'}`)
        await Bun.sleep(1_000)
      }
      const counts = new Map<string, number>()
      for (const reading of readings) counts.set(reading, (counts.get(reading) ?? 0) + 1)
      told.push(`in ${readings.length} readings a second apart: ${[...counts].map(([reading, count]) => `${count} times ${reading}`).join(', ')}`)
      const clocks = subject.meta(db => db.query('SELECT name,last_reconcile_at FROM tables WHERE db_id=? ORDER BY name').all(subject.id)) as { name: string; last_reconcile_at: string }[]
      told.push(`says it was reconciled ${clocks.map(c => `${c.name} ${Math.round((Date.now() - Date.parse(c.last_reconcile_at)) / 1000)} s ago`).join(', ')}`)
      writing = false; await writer
      if (kept) {
        const quiet = Date.now()
        await until('they go once the source is quiet', async () => await left('t_cursor') + await left('k_keyed') === 0, 30_000).catch(() => {})
        told.push(`${await left('t_cursor') + await left('k_keyed')} left ${Date.now() - quiet} ms after the writing stopped`)
      }
      ctx.check('polling:deleted-rows-go-while-everything-changes', kept === 0, told.join('; '))
    } finally { writing = false; await writer.catch(() => {}) }
  })
}

/** Every table has a key and no cursor, and changes in every cycle. One gets a column with a value in every row, and loses rows. */
async function columnWhileBusy(ctx: Context) {
  const subject = new Subject(ctx, 'int', 'polling')
  await withSubject(ctx, subject, async () => {
    await subject.seedWith(`CREATE TABLE k_one(id BIGINT PRIMARY KEY, n BIGINT NOT NULL); CREATE TABLE k_two(id BIGINT PRIMARY KEY, n BIGINT NOT NULL);
      INSERT INTO k_one WITH RECURSIVE i(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM i WHERE i<500) SELECT i,0 FROM i; INSERT INTO k_two SELECT * FROM k_one`)
    await subject.connectDatabase()
    await subject.ask('/snapshot', { force: false })
    await until('the first copy landed', async () => (await subject.status()).state === 'polling', 60_000)
    let writing = true, round = 0
    const writer = (async () => {
      while (writing) { round++; await subject.sql(`UPDATE k_one SET n=${round} WHERE id=1; UPDATE k_two SET n=${round} WHERE id=1`); await Bun.sleep(200) }
    })()
    writer.catch(() => {})
    let held = ''
    const arrived = async () => {
      held = await subject.replicaRows('SELECT COUNT(*),COUNT(added),SUM(added=id) FROM k_one').then(rows => rows[0].join('/'), error => String(error).slice(0, 120))
      return held === '497/497/497'
    }
    try {
      await Bun.sleep(10_000)
      const other = await subject.source.connect(subject.schema)
      await other.query('ALTER TABLE k_one ADD COLUMN added BIGINT'); await other.query('UPDATE k_one SET added=id'); await other.query('DELETE FROM k_one WHERE id IN (100,200,300)')
      other.destroy()
      const started = Date.now()
      const deleted = async () => (await subject.replicaRows('SELECT id FROM k_one WHERE id IN (100,200,300)')).length === 0
      await until('the deleted rows go', deleted, 30_000).catch(() => {})
      const gone = await deleted()
      const told = [`${gone ? 'the deleted rows went' : 'the deleted rows are still there'} after ${Date.now() - started} ms`]
      await until('the column arrives', arrived, 60_000).catch(() => {})
      const there = await arrived(), status = await subject.status()
      told.push(`the column ${there ? 'arrived' : 'is not there'} after ${Date.now() - started} ms (rows/filled/right: ${held})`,
        `reads ${status.state}, ${status.tables.map(t => `${t.name} ${t.state}`).join(', ')}, caught_up=${status.replication?.caught_up}`)
      writing = false; await writer
      if (!there) {
        const quiet = Date.now()
        await until('it arrives once the source is quiet', arrived, 30_000).catch(() => {})
        told.push(`${await arrived() ? 'arrived' : `still ${held}`} ${Date.now() - quiet} ms after the writing stopped`)
      }
      subject.notes.push(...told)
      ctx.check('polling:deleted-rows-go-while-everything-changes', gone, told.join('; '))
      ctx.check('polling:a-new-column-arrives-while-everything-changes', there, told.join('; '))
    } finally { writing = false; await writer.catch(() => {}) }
  })
}

export const pollingReadScenarios: Scenario[] = [
  { slug: 'poll-keyless-replaced', area: 'operator', long: true, promise, run: replaced },
  { slug: 'poll-deleted-while-busy', area: 'operator', long: true, promise, run: ctx => deletedWhileBusy(ctx, false) },
  { slug: 'poll-deleted-while-busy-replacing', area: 'operator', long: true, promise, run: ctx => deletedWhileBusy(ctx, true) },
  { slug: 'poll-column-while-busy', area: 'operator', long: true, promise, run: columnWhileBusy },
  { slug: 'poll-dropped-table', area: 'operator', long: true, promise, run: ctx => dropped(ctx, false) },
  { slug: 'poll-dropped-table-during-resync', area: 'operator', long: true, promise, run: ctx => dropped(ctx, true) },
]
