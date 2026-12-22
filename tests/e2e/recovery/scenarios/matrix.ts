import { until, type Context, type Scenario } from '../harness'
import { Subject, withSubject, type Key, type Writes } from '../subject'

export type Kind = 'first' | 'forced' | 'partial' | 'resync'
/**
 * Where the copy ends: a chunk read and not stored after an earlier one was,
 * a chunk stored and not journaled, a table whole and not marked, changes
 * applied after the copy and not checkpointed, everything done and not recorded.
 */
export type Place = 'read' | 'chunk' | 'whole' | 'handoff' | 'final'
export type How = 'error' | 'panic' | 'kill' | 'lost'
export type Cell = [kind: Kind, key: Key, mode: 'cdc' | 'poll', place: Place, how: How, writes: Writes]

/**
 * Every pair of values of two different factors is in at least one cell, but
 * for the one that cannot happen: no source connection is open at `final`.
 * The first eight cells are chosen, the rest were found greedily to cover
 * what they leave; `matrix.test.ts` holds the table to it.
 */
export const cells: Cell[] = [
  ['first', 'nokey', 'cdc', 'read', 'error', 'ins'],
  ['forced', 'nokey', 'cdc', 'chunk', 'panic', 'ins'],
  ['first', 'nokey', 'cdc', 'whole', 'lost', 'ins'],
  ['forced', 'int', 'cdc', 'handoff', 'error', 'upd'],
  ['first', 'comp', 'cdc', 'handoff', 'lost', 'del'],
  ['partial', 'nokey', 'cdc', 'whole', 'kill', 'ins'],
  ['resync', 'nokey', 'cdc', 'chunk', 'error', 'ins'],
  ['resync', 'nokey', 'cdc', 'final', 'kill', 'ins'],
  ['partial', 'comp', 'poll', 'read', 'panic', 'addcol'],
  ['first', 'text', 'poll', 'chunk', 'kill', 'droptab'],
  ['resync', 'int', 'poll', 'whole', 'lost', 'dropcol'],
  ['forced', 'text', 'poll', 'final', 'error', 'del'],
  ['resync', 'text', 'cdc', 'handoff', 'panic', 'dropcol'],
  ['forced', 'comp', 'cdc', 'whole', 'error', 'droptab'],
  ['partial', 'text', 'poll', 'read', 'lost', 'upd'],
  ['first', 'int', 'cdc', 'final', 'panic', 'addcol'],
  ['forced', 'nokey', 'poll', 'handoff', 'kill', 'addcol'],
  ['partial', 'int', 'poll', 'read', 'kill', 'del'],
  ['partial', 'comp', 'poll', 'chunk', 'error', 'dropcol'],
  ['resync', 'comp', 'cdc', 'final', 'kill', 'upd'],
  ['resync', 'nokey', 'cdc', 'whole', 'panic', 'del'],
  ['resync', 'int', 'poll', 'read', 'panic', 'droptab'],
  ['forced', 'nokey', 'cdc', 'read', 'lost', 'dropcol'],
  ['partial', 'nokey', 'cdc', 'handoff', 'lost', 'droptab'],
  ['resync', 'int', 'cdc', 'chunk', 'lost', 'addcol'],
  ['first', 'text', 'poll', 'whole', 'error', 'addcol'],
  ['first', 'nokey', 'cdc', 'whole', 'panic', 'upd'],
  ['first', 'comp', 'poll', 'final', 'kill', 'dropcol'],
  ['resync', 'int', 'poll', 'handoff', 'error', 'ins'],
  ['partial', 'comp', 'cdc', 'final', 'error', 'droptab'],
  ['first', 'text', 'cdc', 'chunk', 'kill', 'ins'],
  ['resync', 'comp', 'cdc', 'handoff', 'lost', 'ins'],
  ['forced', 'text', 'cdc', 'chunk', 'lost', 'upd'],
  ['partial', 'nokey', 'poll', 'chunk', 'error', 'del'],
]
const promise = 'crates/pintail-api/src/snapshot.rs: a copy that ends partway ends in the rows of its source'

/** The copy's failpoint, by its visit: the tables before the subject are copied first. */
function fault([kind, , mode, place]: Cell): string {
  const before = kind === 'resync' ? 0 : kind === 'partial' ? 1 : 2
  switch (place) {
    case 'read': return `snapshot.chunk.before_ingest@${before + 2}`
    case 'chunk': return `snapshot.chunk.after_ingest@${before + 1}`
    case 'whole': return `snapshot.table.before_complete@${before + 1}`
    case 'handoff': return mode === 'cdc' ? 'cdc.after_ingest' : 'poll.after_ingest'
    case 'final': return 'snapshot.before_bookkeeping'
  }
}

async function run(ctx: Context, cell: Cell) {
  const [kind, key, mode, place, how, writes] = cell
  const subject = new Subject(ctx, key, mode === 'cdc' ? 'cdc' : 'polling')
  await withSubject(ctx, subject, async () => {
    const lost = how === 'lost'
    const armed = lost ? '' : `${fault(cell)}=${how === 'kill' ? 'abort' : how}`
    const late = ['b_doomed', 'm_subject', 'z_tail']
    await subject.seed(kind === 'partial')
    if (kind === 'partial') {
      await subject.connectDatabase()
      await subject.configure({ exclude_tables: late })
      await subject.ask('/snapshot', { force: false })
      const wrong = await subject.settle('landed')
      if (wrong.length) throw new Error(`the first copy did not land: ${JSON.stringify(wrong)}`)
      await subject.late()
    } else if (kind !== 'first') await subject.land()

    // One page of the subject after another, until the fault: the first one
    // waits for writes that are later than the copy's position.
    const pages = new RegExp(`^SELECT .+ FROM \`${subject.schema}\`\\.\`m_subject\`.* LIMIT \\?`, 's')
    const cutAt = lost && place !== 'handoff' ? { read: 1, chunk: 2, whole: 3, final: 0 }[place] : 0
    let page = 0, watching = true, cut = false, early = false
    let release = () => {}
    const written = new Promise<void>(resolve => { release = resolve })
    subject.proxy.onExecute = sql => {
      if (!watching || !pages.test(sql)) return 'forward'
      page++
      if (page === 1) {
        early = ctx.logLines(/^failpoint /).length > 0
        return written.then(() => { if (cutAt === 1) { cut = true; subject.proxy.cut() } })
      }
      if (page === cutAt) { cut = true; return 'cut' }
      return 'forward'
    }
    // The server's other writer shares the binary log: with it quiet, no cycle
    // applies anything, and reaches the failpoint, before the copy does.
    await ctx.stopChurn()
    if (kind !== 'first') for (let last = ''; last !== subject.checkpoint();) { last = subject.checkpoint(); await Bun.sleep(1_500) }
    await ctx.restart(armed)
    if (kind === 'first') { await subject.connectDatabase(); await subject.ask('/snapshot', { force: false }) }
    else if (kind === 'forced') await subject.ask('/snapshot', { force: true })
    else if (kind === 'resync') await subject.ask('/tables/m_subject/resync')
    else {
      await subject.api(`${subject.path}/probe`)
      await subject.configure({ exclude_tables: [] })
      await subject.api(`${subject.path}/snapshot`, 'POST', { force: false }).catch(error => {
        // A cycle, or the same copy started by the supervisor: either brings the tables in.
        if (!String(error).includes('HTTP 409:')) throw error
      })
    }
    await until('the copy reads the subject', async () => page > 0, 60_000)
    subject.watch()
    await ctx.startChurn()
    const stream = lost && place === 'handoff'
    subject.startWriting(writes, stream ? 0 : 40)
    await until('writes after the position of the copy', async () => subject.written >= (stream ? 400 : 10), 60_000)
    if (stream) subject.proxy.streamPace = 4096
    ctx.check('copy:fault-is-inside-the-copy', !early)
    release()

    // The source waits with a change of a table until the copy's own transaction has let go of it.
    const change = { addcol: 'ALTER TABLE m_subject ADD COLUMN flag INT NOT NULL DEFAULT 7', dropcol: 'ALTER TABLE m_subject DROP COLUMN note',
      droptab: 'DROP TABLE b_doomed' }[writes as string]
    const fired = () => cut || ctx.logLines(/^failpoint /).length > 0
    let changed = Promise.resolve()
    if (change) {
      await until('the copy holds the table', async () => page >= 2 || fired(), 60_000)
      changed = subject.sql(change)
      changed.catch(() => {})
    }
    if (stream) {
      await until('the binary log is streamed', async () => subject.proxy.streams > 0, 60_000)
      const start = subject.checkpoint()
      await until('a batch is applied', async () => subject.checkpoint() !== start, 60_000)
      subject.proxy.cut(); cut = true
      subject.proxy.streamPace = undefined
    }
    if (lost) {
      await until('the connection is cut', async () => cut, 60_000)
      const failed = async () => (await subject.activity()).some(r => r.status === 'error')
      await until('the loss is on record', failed, 90_000)
      subject.notes.push(`cut at page ${page}`)
    } else await ctx.fired(fault(cell).split('@')[0], how === 'kill' ? 'abort' : how)
    watching = false
    await changed
    if (lost) subject.proxy.restore()
    if (how === 'kill') await ctx.start()

    // Writes go on through the recovery, or for as long as one may take.
    const recovering = Date.now()
    await until('the copy is made good', async () => {
      const now = await subject.status()
      return ['streaming', 'polling'].includes(now.state) && now.tables.some(t => t.name === 'm_subject' && ['streaming', 'polling'].includes(t.state))
    }, 45_000).catch(() => {})
    subject.notes.push(`${Date.now() - recovering}ms; ${subject.seen.slice(0, 12).join(' > ')}`)
    await subject.prove()
  })
}

export const slugOf = ([kind, key, mode, place, how, writes]: Cell) => `mx-${kind}-${key}-${mode}-${place}-${how}-${writes}`
/**
 * The cells the recovery stage runs: one of each kind of copy, key, place and
 * way to end, taken from those that have found a fault. The rest need `--long`.
 */
export const stage = [
  'mx-forced-nokey-cdc-chunk-panic-ins', 'mx-forced-nokey-cdc-read-lost-dropcol', 'mx-forced-comp-cdc-whole-error-droptab',
  'mx-first-text-poll-chunk-kill-droptab', 'mx-forced-text-poll-final-error-del', 'mx-partial-nokey-cdc-whole-kill-ins',
  'mx-resync-nokey-cdc-final-kill-ins', 'mx-forced-int-cdc-handoff-error-upd',
]
export const matrixScenarios: Scenario[] = cells.map(cell => ({ slug: slugOf(cell), area: 'operator', promise, long: !stage.includes(slugOf(cell)), run: ctx => run(ctx, cell) }))
