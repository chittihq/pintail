import { Source, until, type Context, type Mode, type Scenario } from '../harness'
import { exactDiff } from '../policy'
import { Subject, withSubject } from '../subject'

const promise = 'crates/pintail-snapshot/src/lib.rs: a row read by a copy is the row the stream would have written'

/** A server whose defaults are not the ones every other scenario has: latin1 text, and a clock at +05:30. */
const elsewhere = ['--character-set-server=latin1', '--collation-server=latin1_swedish_ci', '--default-time-zone=+05:30']

interface Fixture { tables: string[]; seed: string; write: (round: number) => string; args?: string[] }

/** What latin1 can hold, what it cannot, and names it cannot. */
const text: Fixture = {
  tables: ['words', 'keyed', 'wörter'],
  seed: `CREATE TABLE words(id BIGINT PRIMARY KEY, narrow VARCHAR(60), wide VARCHAR(60) CHARACTER SET utf8mb4, doc TEXT CHARACTER SET utf8mb4,
      kind ENUM('grün','rot'), mark ENUM('✓','✗') CHARACTER SET utf8mb4, body JSON, raw VARBINARY(20));
    INSERT INTO words VALUES(1,'café – naïve €','தமிழ் 漢字 🙂','Ω≈ç√∫ 😀 e\u0301','grün','✓','{"k":"தமிழ் 🙂"}',X'00FF80E9'),
      (2,'plain','plain','plain','rot','✗','{"k":1}',X'41'),(3,NULL,NULL,NULL,NULL,NULL,NULL,NULL);
    CREATE TABLE keyed(code VARCHAR(40) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci PRIMARY KEY, n INT);
    INSERT INTO keyed VALUES('ஆ',1),('é',2),('漢',3),('🙂',4),('z',5);
    CREATE TABLE \`wörter\`(id BIGINT PRIMARY KEY, \`größe\` INT, \`名前\` VARCHAR(20) CHARACTER SET utf8mb4); INSERT INTO \`wörter\` VALUES(1,7,'名'),(2,8,'x')`,
  write: n => `INSERT INTO words VALUES(${n * 10},'neu ü ${n}','புதிய ${n} 🙂','東京 ${n}','grün','✗','{"k":"東京"}',X'E9');
    UPDATE words SET narrow='geändert ß ${n}',wide='மாற்றம் ${n}',mark='✗' WHERE id=2;
    INSERT INTO keyed VALUES('இ${n}',${n}); UPDATE keyed SET n=n+10 WHERE code='漢'; DELETE FROM keyed WHERE code='${n === 1 ? 'ஆ' : 'z'}';
    UPDATE \`wörter\` SET \`größe\`=\`größe\`+1,\`名前\`='改${n}' WHERE id=2`,
}

/** Only text that latin1 cannot hold, under names that it can: nothing here fails loudly when it is read as latin1. */
const wide: Fixture = {
  tables: ['notes'],
  seed: `CREATE TABLE notes(id BIGINT PRIMARY KEY, body VARCHAR(60) CHARACTER SET utf8mb4, mark ENUM('✓','✗') CHARACTER SET utf8mb4);
    INSERT INTO notes VALUES(1,'தமிழ்','✓'),(2,'漢字 🙂','✗'),(3,'plain',NULL)`,
  write: n => `INSERT INTO notes VALUES(${n * 10},'புதிய ${n}','✗'); UPDATE notes SET body='東京 ${n}' WHERE id=2`,
}

/** Instants beside times that have no zone, near midnight and in both halves of the day. */
const time: Fixture = {
  tables: ['moments'],
  seed: `CREATE TABLE moments(id BIGINT PRIMARY KEY, at TIMESTAMP(6) NULL, second TIMESTAMP NULL, wall DATETIME(6), day DATE, clock TIME,
      touched TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP);
    INSERT INTO moments(id,at,second,wall,day,clock) VALUES(1,'2024-03-01 02:15:00.123456','2024-03-01 02:15:00','2024-03-01 02:15:00.123456','2024-03-01','02:15:00'),
      (2,'2024-12-31 23:45:00','2024-12-31 23:45:00','2024-12-31 23:45:00','2024-12-31','23:45:00'),(3,NULL,NULL,NULL,NULL,NULL),
      (4,'1970-01-01 05:30:01','2038-01-19 08:44:07','1970-01-01 05:30:01','1970-01-01','-01:00:00')`,
  write: n => `INSERT INTO moments(id,at,second,wall,day,clock) VALUES(${n * 10},NOW(6),NOW(),'2025-06-0${n} 01:00:00','2025-06-0${n}','01:00:00');
    UPDATE moments SET at='2025-06-0${n} 00:10:00.5',wall='2025-06-0${n} 00:10:00.5' WHERE id=2`,
}

/**
 * A virtual column is computed at each read, and 5.7 computes it in the mode
 * of the session that reads it: this one is an error, for the whole table, in
 * any mode but the one it was made in.
 */
const signed: Fixture = {
  args: ['--sql-mode=NO_ENGINE_SUBSTITUTION,NO_UNSIGNED_SUBTRACTION'],
  tables: ['levels'],
  seed: `CREATE TABLE levels(id BIGINT PRIMARY KEY, low INT UNSIGNED, high INT UNSIGNED, less BIGINT AS (low-high) VIRTUAL);
    INSERT INTO levels(id,low,high) VALUES(1,1,3),(2,5,2),(3,0,4000000000)`,
  write: n => `INSERT INTO levels(id,low,high) VALUES(${n * 10},${n},7); UPDATE levels SET high=${10 + n} WHERE id=2`,
}

async function values(ctx: Context, mode: Mode, fixture: Fixture, image?: string) {
  const source = new Source(false, [...elsewhere, ...fixture.args ?? []], image)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', mode, source)
    await withSubject(ctx, subject, async () => {
      await subject.seedWith(fixture.seed)
      const [[charset, zone]] = await subject.rows('SELECT @@GLOBAL.character_set_server,@@GLOBAL.time_zone')
      ctx.check('session:source-is-elsewhere', charset === 'latin1' && zone === '+05:30', `${charset}, ${zone}`)
      const findings: string[] = []
      // Both sides are read in one zone and one character set, so what differs is the stored value.
      // Rows 1 to 4 came with the first copy; the others, and row 2 once it has changed, by the stream or a poll.
      const rowByRow = async (query: string) => {
        const left = new Map((await subject.rows(query)).map(row => [row[0], row.join()]))
        const right = new Map((await subject.replicaRows(query).catch(() => [])).map(row => [row[0], row.join()]))
        const name = (ids: string[]) => ids.join(', ') || 'none'
        return `; right rows: ${name([...left.keys()].filter(id => right.get(id) === left.get(id)))}; wrong or missing: ${name([...left.keys()].filter(id => right.get(id) !== left.get(id)))}`
      }
      const compare = async (when: string) => {
        for (const table of fixture.tables) {
          const query = `SELECT * FROM \`${table}\` ORDER BY 1`
          let diff: string | undefined = 'not compared'
          await until(`${table} is exact`, async () => {
            await subject.sql("SET time_zone='+00:00'"); await subject.replicaRows("SET time_zone='+00:00'")
            const left = await subject.rows(query), right = await subject.replicaRows(query)
            diff = exactDiff(left.sort(), right.sort())
            return !diff
          }, 25_000).catch(error => { if (diff === 'not compared') diff = String(error).slice(0, 200) })
          const state = (await subject.status()).tables.find(t => t.name === table)?.state
          if (diff) findings.push(`${when}, ${table} reads ${state}: ${diff}${await rowByRow(query)}`)
        }
      }
      const copied = async (known: Set<string>, kind: string) => until(`the ${kind} landed`, async () =>
        (await subject.activity()).some(r => !known.has(r.id) && r.kind === kind && r.status === 'completed'), 60_000)
      const runs = async () => new Set((await subject.activity()).map(r => r.id))
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      await until('the first copy landed', async () => ['streaming', 'polling'].includes((await subject.status()).state), 60_000).catch(async error => {
        const errors = [...new Set((await subject.activity()).filter(r => r.status === 'error').map(r => `${r.kind}: ${r.error}`))]
        throw new Error(`${error}: ${errors.join(' | ').slice(0, 600)}`)
      })
      await compare('after the first copy')
      await subject.sql("SET time_zone='+05:30'"); await subject.sql(fixture.write(1))
      await compare('after changes')
      for (const table of fixture.tables) {
        const known = await runs()
        await subject.ask(`/tables/${encodeURIComponent(table)}/resync`)
        await copied(known, 'resnapshot').catch(error => { findings.push(`${table}: ${error}`) })
      }
      await compare('after a resync')
      await subject.sql("SET time_zone='+05:30'"); await subject.sql(fixture.write(2))
      await compare('after changes on the resynced table')
      const known = await runs()
      await subject.ask('/snapshot', { force: true })
      await copied(known, 'snapshot').catch(error => { findings.push(String(error)) })
      await compare('after a forced copy')
      ctx.check('session:every-value-is-the-sources', findings.length === 0, findings.join(' || '))
    })
  } finally { await source.close() }
}

/**
 * An earlier release is killed inside its first copy: one table is whole, one
 * has its first chunk of 100,000 rows, one is not begun. The build under test
 * takes the directory over, and rows change while neither runs. What was not
 * whole is copied again and right. Under change capture the whole table keeps
 * what the earlier release read, and says so: in the log, and in its status
 * until a resync has put it right. Polling compares it in full by itself.
 */
async function takenOver(ctx: Context, mode: Mode, key: 'id' | 'at', created = false) {
  const source = new Source(false, elsewhere)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', mode, source)
    await withSubject(ctx, subject, async () => {
      const columns = `id BIGINT NOT NULL, at TIMESTAMP NOT NULL, body VARCHAR(40) CHARACTER SET utf8mb4, wall DATETIME, PRIMARY KEY(${key === 'at' ? 'at,id' : 'id'})`
      await subject.seedWith(`SET SESSION cte_max_recursion_depth=200000;
        CREATE TABLE a_whole(${columns}); CREATE TABLE m_cut(${columns}); CREATE TABLE z_later(${columns});
        INSERT INTO m_cut WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<150000)
          SELECT i,'2024-03-01 00:00:00'+INTERVAL i SECOND,CONCAT('தமிழ் ',i),'2024-03-01 00:00:00'+INTERVAL i SECOND FROM n;
        INSERT INTO a_whole SELECT * FROM m_cut WHERE id<=50; INSERT INTO z_later SELECT * FROM m_cut WHERE id<=50`)
      const pages = new RegExp(`^SELECT .+ FROM \`${subject.schema}\`\\.\`m_cut\`.* LIMIT \\?`, 's')
      let page = 0
      subject.proxy.onExecute = sql => pages.test(sql) && ++page >= 2 ? new Promise(() => {}) : 'forward'
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      await until('the earlier release is inside the second chunk', async () => page >= 2, 60_000)
      const before = (await subject.status()).tables.map(t => `${t.name} ${t.state}`).join(', ')
      const tables = ['a_whole', 'm_cut', 'z_later', ...(created ? ['b_held', 'n_down'] : [])]
      const create = (name: string) => subject.sql(`CREATE TABLE ${name}(${columns}); INSERT INTO ${name} SELECT * FROM m_cut WHERE id<=50`)
      if (created) await create('b_held')
      await ctx.stop()
      if (created) await create('n_down')
      subject.proxy.cut(); subject.proxy.onExecute = () => 'forward'; subject.proxy.restore()
      await subject.sql(`SET time_zone='+05:30'; INSERT INTO m_cut VALUES(200000,'2024-03-02 03:00:00','புதிய','2024-03-02 03:00:00'); UPDATE m_cut SET body='மாற்றம்' WHERE id IN (5,120000);
        DELETE FROM m_cut WHERE id IN (6,120001); UPDATE a_whole SET body='மாற்றம்' WHERE id=7; INSERT INTO a_whole VALUES(60,NOW(),'புதிய',NOW())`)
      await ctx.upgrade()
      const findings: string[] = []
      const wanted = mode === 'cdc' ? 'streaming' : 'polling'
      const advice = async () => (await subject.status()).tables.filter(t => t.resync_advised).map(t => `${t.name}(${t.resync_advised!.columns.map(c => `${c.name}:${c.defect}`).sort().join()})`).sort().join(' ')
      const states = async () => (await subject.status()).tables.map(t => `${t.name} ${t.state}`).join(', ')
      await until('every table is live', async () => { const status = await subject.status(); return status.state === wanted && tables.every(name => status.tables.some(t => t.name === name)) && status.tables.every(t => t.state === wanted) }, 120_000)
        .catch(async () => { findings.push(`not live after 120 s: ${await states()}`) })
      if (mode === 'cdc') {
        const expected = 'a_whole(at:copied_in_server_zone,body:copied_in_server_charset)'
        await until('the advice is given', async () => await advice() === expected, 30_000).catch(async () => { findings.push(`the status advises ${await advice() || 'nothing'}, wanted ${expected}`) })
        const logged = [...new Set(ctx.logLines(/replication\.resync_advised database=/).map(line => /table=(\S+ columns=[^:]*)/.exec(line)?.[1] ?? line))].join('; ')
        if (logged !== 'a_whole columns=at (TIMESTAMP), body (text)') findings.push(`the log advises ${logged || 'nothing'}`)
      }
      const exact = async (table: string, when: string) => {
        let told = 'not compared'
        await until(`${table} is exact`, async () => {
          await subject.sql("SET time_zone='+00:00'"); await subject.replicaRows("SET time_zone='+00:00'")
          const query = `SELECT id,at,body,wall FROM ${table} ORDER BY id`
          const left = await subject.rows(query), right = await subject.replicaRows(query)
          const mirrored = new Map(right.map(row => [row[0], row.join()]))
          const missing = left.filter(row => !mirrored.has(row[0])).length
          const wrong = left.filter(row => mirrored.has(row[0]) && mirrored.get(row[0]) !== row.join())
          told = `expected ${left.length}, found ${right.length}; ${missing} missing, ${wrong.length} with another value${wrong[0] ? `, such as ${wrong[0].join()} read as ${mirrored.get(wrong[0][0])}` : ''}`
          return right.length === left.length && !missing && !wrong.length
        }, 45_000).catch(error => { if (told === 'not compared') told = String(error).slice(0, 300); findings.push(`${when}, ${table}: ${told}`) })
        const state = (await subject.status()).tables.find(t => t.name === table)?.state
        subject.notes.push(`${when}, ${table} ${state}: ${told}`)
        if (state !== wanted) findings.push(`${when}, ${table} is ${state}`)
      }
      for (const table of tables) if (mode !== 'cdc' || table !== 'a_whole') await exact(table, 'after the upgrade')
      if (mode === 'cdc') {
        await subject.sql("SET time_zone='+00:00'"); await subject.replicaRows("SET time_zone='+00:00'")
        subject.notes.push(`before its resync a_whole holds ${(await subject.replicaRows('SELECT COUNT(*) FROM a_whole'))[0][0]} rows for ${(await subject.rows('SELECT COUNT(*) FROM a_whole'))[0][0]}`)
        const known = new Set((await subject.activity()).map(r => r.id))
        await subject.ask('/tables/a_whole/resync')
        await until('a_whole is copied', async () => (await subject.activity()).some(r => !known.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000).catch(error => { findings.push(String(error)) })
        for (const table of tables) await exact(table, 'after the resync')
        if (await advice()) findings.push(`after the resync it still advises ${await advice()}`)
        await ctx.restart()
        await exact('a_whole', 'after a restart')
        if (await advice()) findings.push(`after a restart it still advises ${await advice()}`)
      }
      ctx.check('session:every-row-is-right-after-the-upgrade', findings.length === 0, `left by the earlier release: ${before}; ${(findings.length ? findings : subject.notes).join(' || ')}`)
    })
  } finally { await source.close() }
}

/**
 * An earlier release had finished its first copy. Nothing rereads those tables
 * by itself under change capture: the status names them, and an operator's
 * resync repairs them. Until then they go on answering and following.
 */
async function advised(ctx: Context) {
  const source = new Source(false, elsewhere)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'cdc', source)
    subject.leftOut = ['x_left']
    await withSubject(ctx, subject, async () => {
      await subject.seedWith(`CREATE TABLE a_both(id BIGINT PRIMARY KEY, at TIMESTAMP NULL, body VARCHAR(40) CHARACTER SET utf8mb4, narrow VARCHAR(40));
        CREATE TABLE b_plain(id BIGINT PRIMARY KEY, n INT, narrow VARCHAR(40), wall DATETIME); CREATE TABLE c_wide(id BIGINT PRIMARY KEY, body VARCHAR(40) CHARACTER SET utf8mb4);
        CREATE TABLE x_left(id BIGINT PRIMARY KEY, mark ENUM('✓','✗') CHARACTER SET utf8mb4);
        INSERT INTO a_both VALUES(1,'2024-03-01 02:15:00','தமிழ்','é'),(2,'2024-03-01 03:15:00','漢字','ü'); INSERT INTO b_plain VALUES(1,1,'é','2024-03-01 02:15:00'),(2,2,'ü',NULL);
        INSERT INTO c_wide VALUES(1,'தமிழ்'),(2,'漢字'); INSERT INTO x_left VALUES(1,'✓')`)
      const tables = ['a_both', 'b_plain', 'c_wide']
      const write = (id: number) => subject.sql(`SET time_zone='+05:30'; INSERT INTO a_both VALUES(${id},'2025-01-01 00:30:00','புதிய','ö'); INSERT INTO b_plain VALUES(${id},${id},'ö',NOW()); INSERT INTO c_wide VALUES(${id},'புதிய'); INSERT INTO x_left VALUES(${id},'✗')`)
      const read = async (table: string) => {
        await subject.sql("SET time_zone='+00:00'"); await subject.replicaRows("SET time_zone='+00:00'")
        const query = `SELECT * FROM ${table} ORDER BY id`
        return [await subject.rows(query), await subject.replicaRows(query)] as const
      }
      const holds = async (id: number) => { for (const table of tables) if (!(await read(table))[1].some(row => row[0] === String(id))) return false; return true }
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      await until('the earlier release streams', async () => (await subject.status()).state === 'streaming', 60_000)
      await write(10); await until('its stream goes on', () => holds(10))
      const [source1, mirror1] = await read('a_both')
      ctx.check('session:the-earlier-release-stored-it-wrong', exactDiff([...source1], [...mirror1]) !== undefined)
      await ctx.stop()
      await write(11)
      await ctx.upgrade()
      const known = new Set((await subject.activity()).map(r => r.id))
      const findings: string[] = []
      // Half a minute with a change now and then: nothing is emptied, nothing copied by itself.
      let least = Infinity
      for (let round = 0; round < 60; round++) {
        if (round % 20 === 0) await write(20 + round)
        for (const table of tables) {
          const rows = await subject.replicaRows(`SELECT COUNT(*) FROM ${table}`).then(r => Number(r[0][0]), error => { findings.push(`${table} refused: ${String(error).slice(0, 160)}`); return Infinity })
          least = Math.min(least, rows)
        }
        if (findings.length > 3) break
        await Bun.sleep(500)
      }
      if (least < 3) findings.push(`a table answered with ${least} of at least 3 rows`)
      await until('the stream goes on', () => holds(60)).catch(() => { findings.push('the rows written after the upgrade did not arrive') })
      const copies = (await subject.activity()).filter(r => !known.has(r.id) && /snapshot/.test(r.kind))
      if (copies.length) findings.push(`copied by itself: ${copies.map(r => `${r.kind} ${r.status} ${r.error ?? ''}`).join(', ')}`)
      const advice = async () => (await subject.status()).tables.filter(t => t.resync_advised).map(t => `${t.name}(${t.resync_advised!.columns.map(c => `${c.name}:${c.defect}`).sort().join()})`).sort().join(' ')
      const expected = 'a_both(at:copied_in_server_zone,body:copied_in_server_charset) c_wide(body:copied_in_server_charset)'
      await until('the advice is given', async () => await advice() === expected, 30_000).catch(async () => { findings.push(`advises ${await advice() || 'nothing'}, wanted ${expected}`) })
      const logged = ctx.logLines(/replication\.resync_advised database=/).map(line => /table=(\S+)/.exec(line)?.[1] ?? line).sort()
      if ([...new Set(logged)].join() !== 'a_both,c_wide') findings.push(`the log names ${logged.join() || 'nothing'}`)
      const left = async () => { const state = (await subject.status()).tables.find(t => t.name === 'x_left')?.state; return state === undefined || state === 'excluded' ? '' : `the excluded table is ${state}` }
      if (await left()) findings.push(await left())
      for (const table of ['a_both', 'c_wide']) {
        const before = new Set((await subject.activity()).map(r => r.id))
        await subject.ask(`/tables/${table}/resync`)
        await until(`${table} is copied`, async () => (await subject.activity()).some(r => !before.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000).catch(error => { findings.push(String(error)) })
      }
      await write(90)
      const right = async (when: string) => {
        await until('the stream goes on', () => holds(90)).catch(() => {})
        for (const table of tables) {
          const [wanted, found] = await read(table)
          const diff = exactDiff([...wanted].sort(), [...found].sort())
          if (diff) findings.push(`${when}, ${table}: ${diff}`)
        }
        if (await advice()) findings.push(`${when} it still advises ${await advice()}`)
        if (await left()) findings.push(`${when} ${await left()}`)
      }
      await right('after the resyncs')
      await ctx.restart()
      await right('after a restart')
      ctx.check('session:advised-and-repaired-by-a-resync', findings.length === 0, findings.join(' || '))
    })
  } finally { await source.close() }
}

/**
 * An earlier release copied two tables with labels in their keys, in more than
 * one page. It asked for the next page by the label's text: what does the one
 * lack whose labels are not in the order of the alphabet, and is it named?
 */
async function labelsPassedOver(ctx: Context) {
  const subject = new Subject(ctx, 'int', 'cdc')
  await withSubject(ctx, subject, async () => {
    const rows = 'WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d WHERE n<239999) SELECT 1+n DIV 120000,n FROM d'
    await subject.seedWith(`SET cte_max_recursion_depth=300000; CREATE TABLE k_state(k ENUM('open','closed') NOT NULL, id INT NOT NULL, PRIMARY KEY(k,id)); INSERT INTO k_state ${rows};
      CREATE TABLE k_sorted(k ENUM('closed','open') NOT NULL, id INT NOT NULL, PRIMARY KEY(k,id)); INSERT INTO k_sorted ${rows}`)
    await subject.connectDatabase()
    await subject.ask('/snapshot', { force: false })
    await until('the earlier release streams', async () => (await subject.status()).state === 'streaming', 120_000)
    const held = async (table: string) => Number((await subject.replicaRows(`SELECT COUNT(*) FROM ${table}`))[0][0])
    const lacking = await held('k_state')
    ctx.check('session:the-earlier-release-passed-rows-over', lacking < 240_000, `${lacking} of 240000`)
    await ctx.stop()
    await ctx.upgrade()
    const advice = async () => (await subject.status()).tables.filter(t => t.resync_advised).map(t => `${t.name}(${t.resync_advised!.reason})`).join()
    await until('the advice is given', async () => !!await advice(), 30_000).catch(() => {})
    const given = [await advice(), String(await held('k_sorted'))]
    await subject.ask('/tables/k_state/resync')
    await until('the table is copied', async () => await held('k_state').catch(() => 0) === 240_000, 120_000).catch(() => {})
    const after = [String(await held('k_state')), await advice()]
    ctx.check('session:a-table-that-lacks-rows-is-named-until-it-is-copied', given.join() === 'k_state(copy_passed_rows_over),240000' && after.join() === '240000,',
      `had ${lacking}, advised ${given.join(' ')}, after the resync ${after.join(' ')}`)
  })
}

/**
 * Polling, and an earlier release had finished its first copy: every table is
 * compared in full once. The comparison is held at its third page while rows
 * are inserted, changed and deleted on both sides of it. A database that reads
 * as caught up holds what the source holds, and the source is quiet by then.
 */
async function comparedWhileWriting(ctx: Context) {
  const source = new Source(false, elsewhere)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', 'polling', source)
    // A row deleted behind the page is found by the next reconciliation, and not before.
    subject.reconcileSeconds = 90
    await withSubject(ctx, subject, async () => {
      const total = 60_000
      await subject.seedWith(`SET SESSION cte_max_recursion_depth=100000;
        CREATE TABLE k_keyed(id BIGINT PRIMARY KEY, at TIMESTAMP NOT NULL, body VARCHAR(40) CHARACTER SET utf8mb4, narrow VARCHAR(20));
        CREATE TABLE s_text(code VARCHAR(20) CHARACTER SET utf8mb4 PRIMARY KEY, id BIGINT NOT NULL, at TIMESTAMP NOT NULL, body VARCHAR(40) CHARACTER SET utf8mb4);
        CREATE TABLE t_cursor(id BIGINT PRIMARY KEY, updated_at TIMESTAMP(6) NOT NULL, body VARCHAR(40) CHARACTER SET utf8mb4, narrow VARCHAR(20));
        INSERT INTO k_keyed WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<${total}) SELECT i,'2024-03-01 00:00:00'+INTERVAL i SECOND,CONCAT('தமிழ் ',i),'é' FROM n;
        INSERT INTO t_cursor SELECT id,at,body,narrow FROM k_keyed; INSERT INTO s_text SELECT CONCAT('ஆ',id),id,at,body FROM k_keyed WHERE id<=2000`)
      const tables = ['k_keyed', 's_text', 't_cursor']
      const write = (round: number) => {
        // Behind the held page, inside it, ahead of it, and past the end.
        const at = [5, 9_000, 25_000, 45_000, 59_990].map(id => id + round * 3)
        return subject.sql(`SET time_zone='+05:30'; ${['k_keyed', 't_cursor'].map(table => {
          const stamp = table === 'k_keyed' ? 'at' : 'updated_at'
          return `UPDATE ${table} SET body='மாற்றம் ${round}',${stamp}=NOW() WHERE id IN (${at.join()}); DELETE FROM ${table} WHERE id IN (${at.map(id => id + 1).join()});
            INSERT INTO ${table} VALUES(${-round},NOW(),'புதிய','ö'),(${70_000 + round},NOW(),'புதிய','ö')`
        }).join(';')}; UPDATE s_text SET body='மாற்றம்' WHERE id=${10 + round}; DELETE FROM s_text WHERE id=${100 + round}; INSERT INTO s_text VALUES('இ${round}',${5000 + round},NOW(),'புதிய')`)
      }
      const digest = (table: string) => `SELECT COUNT(*),COALESCE(SUM(CRC32(CONCAT_WS('|',${{ k_keyed: 'id,at,body,narrow', s_text: 'code,id,at,body', t_cursor: 'id,updated_at,body,narrow' }[table]}))),0) FROM ${table}`
      const wrong = async () => {
        await subject.sql("SET time_zone='+00:00'"); await subject.replicaRows("SET time_zone='+00:00'")
        const different: string[] = []
        for (const table of tables) {
          const [left, right] = [await subject.rows(digest(table)), await subject.replicaRows(digest(table))]
          if (left[0].join() !== right[0].join()) different.push(`${table} ${left[0].join('/')} read as ${right[0].join('/')}`)
        }
        return different
      }
      const stale = async () => {
        const told: string[] = []
        for (const table of ['k_keyed', 't_cursor']) {
          const kept = new Set((await subject.rows(`SELECT id FROM ${table}`)).map(row => row[0]))
          told.push(`${table} ${(await subject.replicaRows(`SELECT id FROM ${table}`)).map(row => row[0]).filter(id => !kept.has(id)).slice(0, 12).join(' ') || 'none'}`)
        }
        return told.join(', ')
      }
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      await until('the earlier release polls', async () => (await subject.status()).state === 'polling', 90_000)
      // Its first polls are done, so that it leaves a cursor and checksums behind.
      await until('it has polled every table', async () => Number(subject.meta(db => (db.query('SELECT COUNT(*) AS n FROM poll_states WHERE db_id=? AND version>2').get(subject.id) as { n: number }).n)) === 3, 60_000)
      const before = await wrong()
      ctx.check('session:the-earlier-release-stored-it-wrong', before.length === 3, before.join(' || '))
      await ctx.stop()
      await write(1)

      const held: string[] = []
      const pages = new Map<string, number>()
      subject.proxy.onExecute = sql => {
        const table = /FROM `[^`]+`\.`(k_keyed|t_cursor)`.* LIMIT 10000/s.exec(sql)?.[1]
        if (!table) return 'forward'
        const page = (pages.get(table) ?? 0) + 1
        pages.set(table, page)
        if (page !== 3) return 'forward'
        // The page is asked for once the rows have changed.
        return write(held.length + 2).then(() => { held.push(table) })
      }
      await ctx.upgrade()
      const early: string[] = []
      let samples = 0, caught = 0, exactAt = 0
      const started = Date.now()
      const last: string[] = []
      while (Date.now() - started < 240_000) {
        // The status first: with a quiet source, what is wrong after it was wrong at it.
        const status = await subject.status().catch(() => undefined)
        const quiet = held.length === 2
        const different = await wrong().catch(error => [String(error).slice(0, 160)])
        samples++
        if (status?.replication?.caught_up) {
          caught++
          if (different.length && (quiet || !held.length)) early.push(`${Date.now() - started} ms (last cycle ended ${status.replication.last_cycle_seconds} s before): ${different.join(', ')}; deleted at the source and still served: ${await stale()}`)
        }
        last.splice(0, last.length, ...different)
        if (quiet && !different.length) { exactAt ||= Date.now() - started; if (status?.replication?.caught_up) break }
        await Bun.sleep(500)
      }
      const compared = ctx.logLines(/comparing it in full once/).map(line => /table=(\S+)/.exec(line)?.[1])
      const told = `${samples} samples, ${caught} caught up; written into at the third page: ${held.join(', ') || 'none'}; compared in full: ${compared.join(', ') || 'none'}; exact after ${exactAt ? `${exactAt} ms` : 'never'}`
      subject.notes.push(told)
      ctx.check('session:written-while-it-compared', held.length === 2, told)
      ctx.check('session:every-row-is-right-after-the-comparison', !last.length && exactAt > 0, `${last.join(' || ')}; ${told}`)
      ctx.check('session:never-caught-up-with-a-wrong-row', early.length === 0, `${early.length} times: ${early.slice(0, 3).join(' || ')}; ${told}`)
    })
  } finally { await source.close() }
}

/**
 * A server whose own settings change what a read answers: CHAR values padded to
 * their full length, and statements that end after a few milliseconds. A
 * virtual column is computed at each read; MariaDB refuses one of a CHAR, as
 * its value would depend on the mode.
 */
async function hostile(ctx: Context, mode: Mode, limited: boolean, image?: string) {
  const source = new Source(false, [], image)
  try {
    await source.start()
    const subject = new Subject(ctx, 'int', mode, source)
    await withSubject(ctx, subject, async () => {
      // Its own sessions, which compare, are open by then and keep what they have.
      await subject.seed()
      await subject.sql(`CREATE TABLE c_padded(code CHAR(12) PRIMARY KEY, fixed CHAR(20) NOT NULL DEFAULT 'x', kind ENUM('a','b'), n INT,
          glued VARCHAR(40) ${image ? "DEFAULT 'x'" : "AS (CONCAT(fixed,'|')) VIRTUAL"});
        INSERT INTO c_padded(code,fixed,kind,n) VALUES('a','one','a',1),('b','','b',2),('c  d','two words',NULL,3)`)
      const limit = image ? 'max_statement_time=0.002' : 'max_execution_time=2'
      await subject.sql(`SET GLOBAL sql_mode='PAD_CHAR_TO_FULL_LENGTH,ANSI_QUOTES,NO_BACKSLASH_ESCAPES'${limited ? `; SET GLOBAL ${limit}` : ''}`)
      await subject.land()
      const changes = async (n: number) => {
        await subject.sql(`INSERT INTO c_padded(code,fixed,kind,n) VALUES('n${n}','new ${n}','a',${n}); UPDATE c_padded SET fixed='set ${n}' WHERE code='b'; DELETE FROM c_padded WHERE code='${n === 1 ? 'a' : 'n1'}';
          UPDATE m_subject SET body='set ${n}' WHERE id IN (7,120007); DELETE FROM m_subject WHERE id=${n}`)
        const wrong = await subject.settle(`changes-${n}`)
        ctx.check(`session:right-after-changes-${n}`, !wrong.length, JSON.stringify(wrong))
      }
      await changes(1)
      const known = new Set((await subject.activity()).map(r => r.id))
      await subject.ask('/tables/m_subject/resync')
      await until('the table is copied', async () => (await subject.activity()).some(r => !known.has(r.id) && r.kind === 'resnapshot' && r.status === 'completed'), 60_000)
      await changes(2)
      // What a client reads, to the byte: a comparison of padded values with trimmed ones can be equal.
      const query = 'SELECT code,CHAR_LENGTH(code),CHAR_LENGTH(fixed),CHAR_LENGTH(glued) FROM c_padded ORDER BY code'
      const [left, right] = [await subject.rows(query), await subject.replicaRows(query)]
      ctx.check('session:no-value-is-padded', exactDiff(left, right) === undefined, `${JSON.stringify(left)} read as ${JSON.stringify(right)}`)
      const errors = [...new Set((await subject.activity()).filter(r => r.status === 'error').map(r => `${r.kind}: ${r.error?.slice(0, 200)}`))]
      ctx.check('session:nothing-was-cut-off', !errors.length, errors.join(' | '))
      await subject.prove()
    })
  } finally { await source.close() }
}

/** Only with an earlier release to start from. */
const upgrades: Scenario[] = !process.env.PINTAIL_RECOVERY_EARLIER ? [] : (['cdc', 'polling'] as const).flatMap(mode => (['id', 'at'] as const).map(key => ({
  slug: `session-upgrade-in-first-copy-${key}-${mode === 'cdc' ? 'cdc' : 'poll'}`, area: 'operator' as const, promise, earlier: true, long: true,
  run: (ctx: Context) => takenOver(ctx, mode, key) }))).concat((['cdc', 'polling'] as const).map(mode => ({
  slug: `session-upgrade-table-created-${mode === 'cdc' ? 'cdc' : 'poll'}`, area: 'operator' as const, promise, earlier: true, long: true,
  run: (ctx: Context) => takenOver(ctx, mode, 'id', true) })), [{ slug: 'session-upgrade-after-first-copy', area: 'operator', promise, earlier: true, long: true, run: advised },
  { slug: 'session-upgrade-labels-passed-over', area: 'operator', promise: 'crates/pintail-api/src/value_audit.rs: a table whose copy passed rows over is named', earlier: true, long: true, run: labelsPassedOver },
  { slug: 'session-upgrade-compared-while-writing', area: 'operator', promise, earlier: true, long: true, run: comparedWhileWriting }])

export const sessionScenarios: Scenario[] = [...upgrades,
  { slug: 'session-limited-cdc', area: 'operator', promise, run: ctx => hostile(ctx, 'cdc', true) },
  { slug: 'session-limited-poll', area: 'operator', long: true, promise, run: ctx => hostile(ctx, 'polling', true) },
  { slug: 'session-limited-mariadb', area: 'operator', long: true, promise, run: ctx => hostile(ctx, 'cdc', true, 'mariadb:11.4') },
  { slug: 'session-padded-cdc', area: 'operator', long: true, promise, run: ctx => hostile(ctx, 'cdc', false) },
  { slug: 'session-padded-poll', area: 'operator', promise, run: ctx => hostile(ctx, 'polling', false) },
  { slug: 'session-signed-cdc-57', area: 'operator', promise, run: ctx => values(ctx, 'cdc', signed, 'mysql:5.7') },
  { slug: 'session-wide-cdc-57', area: 'operator', long: true, promise, run: ctx => values(ctx, 'cdc', wide, 'mysql:5.7') }, ...([['text', text], ['wide', wide], ['time', time]] as const).flatMap(([name, fixture]) =>
  (['cdc', 'polling'] as const).map(mode => ({ slug: `session-${name}-${mode === 'cdc' ? 'cdc' : 'poll'}`, area: 'operator' as const, promise,
    run: (ctx: Context) => values(ctx, mode, fixture) })))]
