import { Source, until, type Context, type Scenario } from '../harness'
import { PAGE, Subject, withSubject, type Status } from '../subject'

const promise = 'crates/pintail-api/src/snapshot.rs: a copy that is owed ends in the rows of its source, whatever happens meanwhile'
/** Only a probe asks for the foreign keys; no cycle of the stream does. */
const PROBE = /REFERENTIAL_CONSTRAINTS/i
const live = (state: string) => ['streaming', 'polling'].includes(state)
const failures = async (subject: Subject) => (await subject.activity()).filter(r => r.status === 'error' && r.kind === 'snapshot').length
const pagesOf = (subject: Subject) => new RegExp(`^SELECT .+ FROM \`${subject.schema}\`\\.\`m_subject\`.* LIMIT \\?`, 's')

/** The first copy loses its source after one page of the subject, and stays without it until `restore`. */
async function unfinishedFirst(subject: Subject, probeFirst?: () => Promise<void>) {
  let page = 0
  const pages = pagesOf(subject)
  subject.proxy.onExecute = sql => pages.test(sql) && ++page === 2 ? 'cut' : 'forward'
  await subject.connectDatabase()
  await probeFirst?.()
  subject.watch()
  await subject.ask('/snapshot', { force: false })
  await until('the first copy fails after a page', async () => page >= 2 && await failures(subject) > 0, 60_000)
  subject.proxy.onExecute = () => 'forward'
}

/** A forced snapshot fails between forgetting the mirror and clearing its stores; the next attempt finds no source. */
async function unfinishedForced(ctx: Context, subject: Subject) {
  await ctx.restart('snapshot.before_targets=error')
  subject.proxy.onExecute = () => ctx.logLines(/^failpoint snapshot\.before_targets/).length ? 'cut' : 'forward'
  await subject.ask('/snapshot', { force: true })
  await ctx.fired('snapshot.before_targets', 'error')
  await until('the attempt after it fails too', async () => await failures(subject) >= 2, 60_000)
  subject.proxy.onExecute = () => 'forward'
}

const owed = (slug: string, run: (ctx: Context) => Promise<void>): Scenario => ({ slug, area: 'operator', promise, run })
const with_ = (key: 'int' | 'nokey', mode: 'cdc' | 'polling', body: (ctx: Context, subject: Subject) => Promise<void>) => async (ctx: Context) => {
  const subject = new Subject(ctx, key, mode)
  await withSubject(ctx, subject, () => body(ctx, subject))
}

/** A source that breaks the copy at the same page every time. */
async function forever(ctx: Context, subject: Subject, forced: boolean) {
  await subject.seed()
  if (forced) await subject.land(); else await subject.connectDatabase()
  const pages = pagesOf(subject)
  let cuts = 0
  const reads: number[] = []
  subject.proxy.onExecute = sql => {
    if (!pages.test(sql)) return 'forward'
    // Every page but a table's first one starts after a key.
    if (!/ WHERE /.test(sql)) { reads.push(Date.now()); return 'forward' }
    cuts++; setTimeout(() => subject.proxy.restore(), 200)
    return 'cut'
  }
  reads.length = 0; cuts = 0
  const known = new Set((await subject.activity()).map(r => r.id))
  subject.watch()
  const started = Date.now()
  await subject.ask('/snapshot', { force: forced })
  await Bun.sleep(100_000)
  const seconds = (Date.now() - started) / 1000
  // Copies, whole or of one table; the stream's own cycles read no table.
  const runs = (await subject.activity()).filter(r => !known.has(r.id) && r.kind !== 'cdc')
  const status = await subject.status()
  const sent = reads.length * PAGE
  const gaps = reads.slice(1).map((at, i) => (at - reads[i]) / 1000)
  const measured = `${runs.length} copies (${runs.filter(r => r.kind === 'snapshot').length} whole), ${cuts} cuts, ${sent} rows read in ${seconds.toFixed(0)}s; reads ${status.state}`
  ctx.check('owed:load-was-measured', cuts > 0, measured)
  // Other tables of the database may be copied in between: only this one keeps failing.
  // The first table copy may follow the failed full copy at once. Nothing else may.
  ctx.check('owed:attempts-are-apart', gaps.length > 1 && gaps.slice(1).every(gap => gap >= 15), `seconds between attempts: ${gaps.map(gap => gap.toFixed(1)).join(', ')}; ${measured}`)
  ctx.check('owed:rows-read-are-bounded', sent <= (seconds / 15 + 2) * PAGE, measured)
  ctx.check('owed:never-live', !live(status.state) || !status.tables.some(t => t.name === 'm_subject' && live(t.state)), measured)
  subject.proxy.onExecute = () => 'forward'
  // The gap between attempts may have grown to minutes by now.
  await subject.prove(240_000)
}

/**
 * The source has purged the position of a live mirror, so a cycle copies the
 * whole database again. `at` says where that copy is held when `act` comes.
 */
async function purgeRecovery(ctx: Context, subject: Subject, at: 'probe' | 'page', act: (release: () => void) => Promise<void>, change = '') {
  await subject.seed()
  await subject.land()
  await ctx.stop()
  subject.startWriting('upd', 5)
  await until('writes the mirror has not read', async () => subject.written >= 100)
  if (change) await subject.sql(change)
  await subject.sql('FLUSH BINARY LOGS; FLUSH BINARY LOGS')
  const [[file]] = await subject.rows('SHOW BINARY LOG STATUS')
  await subject.sql(`PURGE BINARY LOGS TO '${file}'`)
  const wanted = at === 'page' ? pagesOf(subject) : PROBE
  let held = false, release = () => {}
  const gate = new Promise<void>(resolve => { release = resolve })
  subject.proxy.onExecute = sql => { if (held || !wanted.test(sql)) return 'forward'; held = true; return gate }
  await ctx.start()
  await ctx.diagnostic(/cdc\.resnapshot .*unavailable source position/)
  await until(`the recovery is held at its ${at}`, async () => held, 60_000)
  await subject.stopWriting()
  subject.startWriting('upd')
  subject.watch()
  try { await act(release) } finally { release(); subject.proxy.onExecute = () => 'forward' }
  await subject.answers('soon after')
  // Nobody acts any more: replication has to come back by itself.
  await until('replicating again', async () => live((await subject.status()).state), 60_000).catch(() => {})
  await subject.prove()
}
/** An operator's own copy of a small table takes the job slot from whatever holds it. */
const takeOver = (subject: Subject) => subject.api(`${subject.path}/tables/a_side/resync`, 'POST')
  .then(() => { subject.notes.push('the resync was accepted') }, error => { subject.notes.push(`the resync was refused: ${String(error).slice(0, 120)}`) })

/** A parent and a child whose key holds the parent's, three rows to each. */
const FAMILY = `${Subject.small('fk_parent')}
    CREATE TABLE fk_child(parent_id BIGINT NOT NULL, line BIGINT NOT NULL, body VARCHAR(40), PRIMARY KEY(parent_id,line),
      CONSTRAINT line_parent FOREIGN KEY(parent_id) REFERENCES fk_parent(id) ON DELETE CASCADE ON UPDATE CASCADE);
    INSERT INTO fk_child SELECT p.id,n.line,CONCAT('line-',n.line) FROM fk_parent p CROSS JOIN (SELECT 1 AS line UNION ALL SELECT 2 UNION ALL SELECT 3) n`

/**
 * The first copy ends between a child table and its parent. Before the parent
 * is copied again, the source changes it, and InnoDB changes the child's rows
 * with it: those changes are in no binary log. Needs no failpoint, so a
 * released binary can run it.
 */
async function cascade(subject: Subject, change: string, reconcile: number, options: { grandchild?: boolean; meanwhile?: (parent: RegExp, child: RegExp) => Promise<void> } = {}) {
  subject.reconcileSeconds = reconcile
  await subject.seed()
  await subject.sql(FAMILY)
  // Two steps from the parent, and copied before it as well.
  if (options.grandchild) await subject.sql(`CREATE TABLE fk_grand(parent_id BIGINT NOT NULL, line BIGINT NOT NULL, n INT NOT NULL, body VARCHAR(40), PRIMARY KEY(parent_id,line,n),
      CONSTRAINT grand_child FOREIGN KEY(parent_id,line) REFERENCES fk_child(parent_id,line) ON DELETE CASCADE ON UPDATE CASCADE);
    INSERT INTO fk_grand SELECT parent_id,line,1,'grand' FROM fk_child`)
  const parent = new RegExp(`^SELECT .+ FROM \`${subject.schema}\`\\.\`fk_parent\`.* LIMIT \\?`, 's')
  subject.proxy.onExecute = sql => parent.test(sql) ? 'cut' : 'forward'
  await subject.connectDatabase()
  subject.watch()
  await subject.ask('/snapshot', { force: false })
  await until('the copy fails at the parent', async () => await failures(subject) > 0, 60_000)
  const child = (await subject.status()).tables.find(t => t.name === 'fk_child')
  subject.notes.push(`the child reads ${child?.state} when the parent failed`)
  const [[before]] = await subject.rows('SELECT COUNT(*) FROM fk_child')
  await subject.sql(change)
  const [[after]] = await subject.rows('SELECT COUNT(*) FROM fk_child')
  subject.notes.push(`${before} child rows at the source before the change, ${after} after`)
  subject.proxy.onExecute = () => 'forward'
  const repaired = options.meanwhile?.(parent, new RegExp(` FROM \`${subject.schema}\`\\.\`fk_child\``))
  subject.proxy.restore()
  await repaired
  await until('copied again', async () => live((await subject.status()).state), 45_000).catch(() => {})
  await subject.prove(120_000)
}
/** SIGKILL at the first page of the child that is read after its parent was copied: the repair has begun and cannot have ended. */
const killedInTheRepair = (ctx: Context, subject: Subject) => async (parent: RegExp, child: RegExp) => {
  let copied = false, held = '', release = () => {}
  const gate = new Promise<void>(resolve => { release = resolve })
  subject.proxy.onExecute = sql => {
    if (parent.test(sql)) copied = true
    if (!copied || held || !child.test(sql)) return 'forward'
    held = sql
    return gate
  }
  try {
    await until('the child is read again', async () => !!held, 90_000)
    subject.notes.push(`killed at ${held.slice(0, 120)}`)
    await ctx.stop()
  } finally { release(); subject.proxy.onExecute = () => 'forward' }
  await ctx.start()
}

/** A backup takes it as well, and unlike a copy it leaves the stored probe alone. This one finds no storage. */
async function backUp(subject: Subject) {
  await subject.api(`${subject.path}/backup-config`, 'PUT', { bucket: 'none', prefix: 'none', endpoint: 'http://127.0.0.1:9', access_key_id: 'none',
    secret_access_key: 'none', schedule_minutes: 1440, enabled: false })
  await subject.api(`${subject.path}/backups`, 'POST', {}).then(() => { subject.notes.push('the backup was accepted') },
    error => { subject.notes.push(`the backup was refused: ${String(error).slice(0, 160)}`) })
}

const all: Scenario[] = [
  owed('owed-source-changed-schema', with_('int', 'cdc', async (_ctx, subject) => {
    await subject.seed()
    await unfinishedFirst(subject, () => subject.sql('ALTER TABLE z_tail ADD COLUMN extra INT NOT NULL DEFAULT 3'))
    // The copy selects a column, and a table, the source no longer has.
    await subject.sql('ALTER TABLE m_subject DROP COLUMN note; DROP TABLE b_doomed')
    subject.proxy.restore()
    await subject.prove()
  })),
  owed('owed-new-table', with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed()
    await ctx.restart('snapshot.before_targets=error')
    subject.proxy.onExecute = () => ctx.logLines(/^failpoint snapshot\.before_targets/).length ? 'cut' : 'forward'
    await subject.connectDatabase()
    subject.watch()
    await subject.ask('/snapshot', { force: false })
    await ctx.fired('snapshot.before_targets', 'error')
    await until('the first copy has failed', async () => await failures(subject) >= 1)
    await subject.sql(Subject.small('n_new'))
    subject.proxy.onExecute = () => 'forward'
    subject.proxy.restore()
    subject.startWriting('ins')
    await until('writes', async () => subject.written > 50)
    await subject.prove()
  })),
  owed('owed-poll-to-cdc', with_('int', 'polling', async (ctx, subject) => {
    await subject.seed()
    // The second table's: the first has been polled, and its position recorded.
    await ctx.restart('poll.after_ingest@2=error')
    const pages = pagesOf(subject)
    let held = false, release = () => {}
    const gate = new Promise<void>(resolve => { release = resolve })
    subject.proxy.onExecute = sql => { if (held || !pages.test(sql)) return 'forward'; held = true; return gate }
    await subject.connectDatabase()
    subject.watch()
    await subject.ask('/snapshot', { force: false })
    await until('the copy reads the subject', async () => held)
    subject.startWriting('upd')
    await until('writes for the first poll to find', async () => subject.written >= 10)
    subject.proxy.onExecute = () => ctx.logLines(/^failpoint poll\.after_ingest/).length ? 'cut' : 'forward'
    release()
    await ctx.fired('poll.after_ingest', 'error')
    await until('the first copy has failed', async () => await failures(subject) >= 1)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'cdc' })
    subject.proxy.onExecute = () => 'forward'
    subject.proxy.restore()
    await Bun.sleep(5_000)
    await subject.prove()
  })),
  // Known to fail until 0.1.9 (docs/limitations.md): every table holds and follows the other server's rows, and the database does not
  // read as caught up, as the position still names the former server's transactions. Says at the end what helps.
  owed('owed-new-source', with_('int', 'cdc', async (ctx, subject) => {
    const other = new Source()
    try {
      await other.start()
      await subject.seed()
      await unfinishedFirst(subject)
      // The same tables with other rows, on another server.
      const second = await other.connect()
      try {
        await second.query(`CREATE DATABASE ${subject.schema}; USE ${subject.schema}; ${Subject.small('a_side', 90, 'other')} ${Subject.small('b_doomed', 90, 'other')} ${subject.createSubject('other')} ${Subject.small('z_tail', 90, 'other')}
          DELETE FROM m_subject WHERE MOD(id,3)=0`)
      } finally { second.destroy() }
      await subject.stopWatching()
      await subject.configure({ dsn: subject.directDsn(other) })
      await subject.follow(other)
      subject.proxy.restore()
      const told = (wrong: Awaited<ReturnType<Subject['settle']>>) => wrong.map(w => `${w.table}: expected ${w.expected}, found ${w.found} (${w.how}); ${w.reads}`).join(' || ') || 'exact and healthy'
      const quiet = await subject.settle('on-the-other-server', 45_000)
      if (quiet.length) {
        await subject.sql("INSERT INTO a_side VALUES(7000,1,'first')")
        const written = await subject.settle('after-the-first-write', 30_000)
        const helps: string[] = []
        const tried = async (what: string) => { helps.push(`${what}: ${(await subject.settle(what.replaceAll(' ', '-'), 30_000)).length ? 'no' : 'yes'}`) }
        await ctx.restart(); await tried('a restart')
        await subject.ask('/tables/a_side/resync'); await tried('a resync of a table')
        await subject.ask('/snapshot', { force: true }); await tried('a forced snapshot')
        ctx.check('owed:another-server-is-followed', false, `while it is quiet: ${told(quiet)}; after the first write there: ${told(written)}; is it caught up after ${helps.join(', ')}`)
      }
      await subject.prove()
    } finally { await other.close() }
  })),
  owed('owed-pause', with_('nokey', 'cdc', async (ctx, subject) => {
    await subject.seed()
    await unfinishedFirst(subject)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'paused' })
    let asked = 0
    subject.proxy.onExecute = () => { asked++; return 'forward' }
    subject.proxy.restore()
    // A copy already on its way when the pause came may still end.
    await Bun.sleep(3_000)
    const before = asked, runs = (await subject.activity()).length
    subject.startWriting('ins')
    await Bun.sleep(20_000)
    const now = await subject.status()
    ctx.check('owed:a-pause-holds', asked === before && (await subject.activity()).length === runs && now.state === 'paused', `${asked - before} statements, reads ${now.state}`)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'cdc' })
    await until('copied again', async () => live((await subject.status()).state), 45_000).catch(() => {})
    await subject.prove()
  })),
  owed('owed-pause-while-probing', with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed()
    await subject.land()
    subject.startWriting('upd'); subject.watch()
    let release = () => {}, held = false
    const gate = new Promise<void>(resolve => { release = resolve })
    subject.proxy.onExecute = sql => { if (held || !PROBE.test(sql)) return 'forward'; held = true; return gate }
    await subject.ask('/snapshot', { force: true })
    await until('the snapshot probes', async () => held, 30_000)
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'paused' })
    release()
    await until('the snapshot is over', async () => (await subject.activity()).filter(r => r.kind === 'snapshot' && r.status !== 'running').length >= 2, 60_000)
    await Bun.sleep(3_000)
    const paused = await subject.status()
    ctx.check('owed:reads-as-paused', paused.state === 'paused', JSON.stringify(paused).slice(0, 400))
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'cdc' })
    await Bun.sleep(5_000)
    await subject.prove()
  })),
  owed('owed-operator-resync', with_('nokey', 'cdc', async (_ctx, subject) => {
    await subject.seed()
    await unfinishedFirst(subject)
    subject.startWriting('ins')
    await until('writes', async () => subject.written >= 20)
    subject.proxy.restore()
    // Whether it is refused or done, the rows are what counts.
    await subject.api(`${subject.path}/tables/m_subject/resync`, 'POST').catch(error => { if (!/HTTP 4\d\d/.test(String(error))) throw error })
    await until('copied again', async () => live((await subject.status()).state), 45_000).catch(() => {})
    await subject.prove()
  })),
  owed('owed-forced-then-plain', with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed()
    await subject.land()
    // Every change goes to disk at once, where a copy that does not clear the store leaves it.
    ctx.env.PINTAIL_MEMTABLE_KB = '1'
    await ctx.restart()
    for (const kind of ['upd', 'del'] as const) {
      const from = subject.written
      subject.startWriting(kind, 5)
      await until(`${kind} replicated`, async () => subject.written >= from + 200, 60_000)
      await subject.stopWriting()
    }
    const wrong = await subject.settle('replicated')
    if (wrong.length) throw new Error(`replication before the fault: ${JSON.stringify(wrong)}`)
    subject.watch()
    await unfinishedForced(ctx, subject)
    // What a mirror kept from its old copy must not survive in the new one.
    await subject.sql("DELETE FROM m_subject WHERE id BETWEEN 200001 AND 200100; UPDATE m_subject SET body='late' WHERE id BETWEEN 200101 AND 200200")
    subject.proxy.restore()
    await subject.ask('/snapshot', { force: false })
    try { await subject.prove() } finally { delete ctx.env.PINTAIL_MEMTABLE_KB }
  })),
  owed('owed-cancelled-by-reset', with_('nokey', 'cdc', async (ctx, subject) => {
    await subject.seed(true)
    await subject.connectDatabase()
    await subject.configure({ exclude_tables: ['b_doomed', 'm_subject', 'z_tail'] })
    await subject.ask('/snapshot', { force: false })
    const landed = await subject.settle('landed')
    if (landed.length) throw new Error(JSON.stringify(landed))
    await subject.late()
    await ctx.restart('reset.before_metadata_wipe=error')
    const pages = pagesOf(subject)
    let page = 0, release = () => {}
    const gate = new Promise<void>(resolve => { release = resolve })
    subject.proxy.onExecute = sql => pages.test(sql) && ++page === 2 ? gate : 'forward'
    await subject.api(`${subject.path}/probe`)
    await subject.configure({ exclude_tables: [] })
    await subject.api(`${subject.path}/snapshot`, 'POST', { force: false }).catch(error => { if (!String(error).includes('HTTP 409:')) throw error })
    await until('the copy holds one page', async () => page >= 2, 60_000)
    subject.watch(); subject.startWriting('ins')
    let answer = 'accepted'
    await subject.api(`${subject.path}/reset`, 'POST').catch(error => { answer = String(error) })
    await ctx.fired('reset.before_metadata_wipe', 'error')
    ctx.check('owed:the-reset-did-not-complete', answer !== 'accepted', answer.slice(0, 200))
    release()
    subject.proxy.onExecute = () => 'forward'
    await Bun.sleep(12_000)
    const reached = Number((await subject.replicaRows('SELECT COALESCE(MAX(seq),0) FROM a_side'))[0][0])
    ctx.check('owed:cycles-went-on', reached > 100, `transaction ${reached} of ${subject.written}; ${JSON.stringify((await subject.status()).tables.map(t => [t.name, t.state]))}`)
    await ctx.restart()
    await Bun.sleep(5_000)
    await subject.prove()
  })),
  owed('owed-never-probed', with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed()
    let asked = 0
    subject.proxy.onExecute = () => { asked++; return 'forward' }
    await subject.connectDatabase(false)
    subject.watch()
    let answer = 'accepted'
    await subject.api(`${subject.path}/snapshot`, 'POST', { force: false }).catch(error => { answer = String(error).slice(0, 160) })
    await Bun.sleep(35_000)
    const status: Status = await subject.status()
    const runs = (await subject.activity()).filter(r => r.kind === 'snapshot')
    const measured = `${answer}; ${runs.length} runs, ${asked} statements in 35s, reads ${status.state}: ${[...new Set(runs.map(r => r.error))].join(' | ')}`
    // Either it brings the mirror in by itself, or it says no and stops: not one failed run after another.
    ctx.check('owed:unprobed-does-not-loop', runs.filter(r => r.status === 'error').length <= 1, measured)
    if (!live(status.state)) { await subject.api(`${subject.path}/probe`); await subject.ask('/snapshot', { force: false }) }
    await subject.prove()
  })),
  owed('owed-forever-first', with_('int', 'cdc', (ctx, subject) => forever(ctx, subject, false))),
  owed('owed-forever-forced', with_('int', 'cdc', (ctx, subject) => forever(ctx, subject, true))),
  owed('purge-recovery-cancelled-probing', with_('int', 'cdc', (ctx, subject) => purgeRecovery(ctx, subject, 'probe', () => takeOver(subject)))),
  owed('purge-recovery-cancelled-copying', with_('int', 'cdc', (ctx, subject) => purgeRecovery(ctx, subject, 'page', () => takeOver(subject)))),
  ...(['probe'] as const).map(at => owed(`purge-recovery-paused-${at}`, with_('int', 'cdc', (ctx, subject) => purgeRecovery(ctx, subject, at, async release => {
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'paused' })
    release()
    await Bun.sleep(8_000)
    await subject.answers('while paused')
    await subject.api(`${subject.path}/mode`, 'POST', { mode: 'cdc' })
  })))),
  owed('purge-recovery-killed-probing', with_('int', 'cdc', (ctx, subject) => purgeRecovery(ctx, subject, 'probe', async release => {
    await ctx.stop()
    release()
    await ctx.start()
  }))),
  // The change is in the logs the source has purged: only a probe can tell of
  // it. One changed table is whole when the process is killed, one is not.
  ...([['addcol', 'ALTER TABLE m_subject ADD COLUMN flag INT NOT NULL DEFAULT 7'], ['dropcol', 'ALTER TABLE m_subject DROP COLUMN note']] as const).map(([name, change]) =>
    owed(`purge-recovery-killed-copying-${name}`, with_('int', 'cdc', (ctx, subject) => purgeRecovery(ctx, subject, 'page', async release => {
      await ctx.stop()
      release()
      await ctx.start()
    }, `${change}; ALTER TABLE a_side ADD COLUMN extra INT NOT NULL DEFAULT 3`)))),
  ...[takeOver, backUp].map(act => owed(`owed-created-table-${act === backUp ? 'backup' : 'resync'}`, with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed(true)
    await subject.sql(`${Subject.small('b_doomed')} ${Subject.small('z_tail')}`)
    await subject.land()
    // One table arrives in the stream, already filled, and its copy ends after
    // a page. Alone, so that no other new table's probe names it meanwhile.
    await ctx.stop()
    await subject.sql(subject.createSubject())
    const pages = pagesOf(subject)
    let page = 0, release = () => {}
    const gate = new Promise<void>(resolve => { release = resolve })
    subject.proxy.onExecute = sql => pages.test(sql) && ++page === 2 ? gate : 'forward'
    await ctx.start()
    await until('the copy holds one page', async () => page >= 2, 60_000)
    subject.watch(); subject.startWriting('del')
    await until('changes behind the page', async () => subject.written >= 50)
    try { await act(subject) } finally { release(); subject.proxy.onExecute = () => 'forward' }
    const starts = () => ctx.logLines(/ snapshot table start .*table=m_subject /).map(line => /completed_chunks=\d+/.exec(line)?.[0])
    await until('the next attempt', async () => starts().length > 1, 60_000)
    subject.notes.push(`attempts began with ${starts().join(', ')}`)
    await until('replicating again', async () => (await subject.status()).tables.some(t => t.name === 'm_subject' && live(t.state)), 60_000).catch(() => {})
    await subject.prove()
  }))),
  // Every five seconds, and at the default: only what the copy itself owes the child can repair it then.
  ...([[5, ''], [600, '-slow']] as const).flatMap(([reconcile, suffix]) => [
    ['replaced', "DELETE FROM fk_parent WHERE id=5; INSERT INTO fk_parent VALUES(5,1,'again')"],
    ['rekeyed', 'UPDATE fk_parent SET id=1005 WHERE id=5'],
    ['deleted', 'DELETE FROM fk_parent WHERE id=5'],
  ].map(([name, change]) => owed(`fk-parent-${name}${suffix}`, with_('int', 'cdc', (_ctx, subject) => cascade(subject, change, reconcile))))),
  // Unproven: `replaced` and `deleted` have failed on no build, nor with the copy's own debt to its children taken out.
  ...([['replaced', "DELETE FROM fk_parent WHERE id=5; INSERT INTO fk_parent VALUES(5,1,'again')"], ['rekeyed', 'UPDATE fk_parent SET id=1005 WHERE id=5'],
    ['deleted', 'DELETE FROM fk_parent WHERE id=5']] as const).map(([name, change]) =>
    owed(`fk-grandchild-${name}`, with_('int', 'cdc', (_ctx, subject) => cascade(subject, change, 600, { grandchild: true })))),
  // The children are queued and the parents' change is not stored. The cycle dies there and the process goes on.
  owed('fk-queued-then-panic', with_('int', 'cdc', async (ctx, subject) => {
    subject.reconcileSeconds = 600
    await subject.seed()
    await subject.sql(FAMILY)
    await subject.land()
    await ctx.restart('cdc.after_cascade_queue=panic')
    subject.watch()
    await subject.sql("DELETE FROM fk_parent WHERE id=5; UPDATE fk_parent SET id=1006 WHERE id=6; DELETE FROM fk_parent WHERE id=7; INSERT INTO fk_parent VALUES(7,1,'again')")
    await ctx.fired('cdc.after_cascade_queue', 'panic')
    await subject.prove()
  })),
  owed('fk-parent-rekeyed-killed', with_('int', 'cdc', (ctx, subject) => cascade(subject, 'UPDATE fk_parent SET id=1005 WHERE id=5', 600, { meanwhile: killedInTheRepair(ctx, subject) }))),
  owed('owed-every-table-fails', with_('int', 'cdc', async (ctx, subject) => {
    await subject.seed()
    await ctx.restart('snapshot.chunk.before_ingest@*=error')
    await subject.connectDatabase()
    subject.watch()
    await subject.ask('/snapshot', { force: false })
    await ctx.fired('snapshot.chunk.before_ingest', 'error')
    const wrong: string[] = []
    const deadline = Date.now() + 20_000
    while (Date.now() < deadline) {
      const now = await subject.status()
      if (live(now.state) && !now.tables.some(t => live(t.state))) wrong.push(`${now.state}, caught_up=${now.replication.caught_up}: ${now.tables.map(t => `${t.name}=${t.state}`).join(' ')}`)
      await Bun.sleep(100)
    }
    ctx.check('owed:not-live-without-a-whole-table', wrong.length === 0, `${wrong.length} samples: ${[...new Set(wrong)].slice(0, 3).join(' | ')}`)
    await ctx.restart()
    await subject.prove()
  })),
]

/** What the recovery stage leaves to `--long`: slow ones, and ones a neighbour covers. */
const long = [/^owed-forever-/, /^owed-operator-resync$/, /^owed-created-table-resync$/,
  /^owed-poll-to-cdc$/, /^fk-parent-(replaced|deleted)$/, /-slow$/,
  // The stage takes it when it can pass.
  /^owed-new-source$/]
export const owedScenarios = all.map(scenario => ({ ...scenario, long: long.some(pattern => pattern.test(scenario.slug)) }))
