import { Source, until, type Context, type Scenario } from '../harness'
import { exactDiff } from '../policy'
import { Subject, withSubject } from '../subject'
import { partialIsNotHealthy } from './purge'

async function pollingCheckpoint(ctx: Context) {
  await ctx.switchMode('polling')
  await until('CDC yields to the first polling cycle',async()=>(await ctx.activity()).some(r=>r.kind==='polling'&&r.status==='completed'))
  const known = new Set((await ctx.activity()).map(r=>r.id))
  await ctx.sql("INSERT INTO audit VALUES('polling-era','must survive handoff')")
  await until('a changed polling cycle copied the polling-era mutation', async () =>
    (await ctx.activity()).some(run => !known.has(run.id) && run.kind === 'polling' && run.status === 'completed' && run.rows > 0)
    && (await ctx.replicaRows("SELECT payload FROM audit WHERE kind='polling-era'"))[0]?.[0] === 'must survive handoff')
  await ctx.stop()
  const state = ctx.durable('polling-handoff')
  ctx.check('handoff:starts-with-polling-checkpoint', state.checkpoints[0]?.kind === 'polling')
}

async function handoff(ctx: Context, failpoint = '') {
  await pollingCheckpoint(ctx)
  await ctx.start(failpoint)
  const known = new Set((await ctx.activity()).map(r => r.id))
  await ctx.switchMode('cdc')
  if (failpoint) {
    await ctx.fired(failpoint.split('@')[0])
    if (failpoint.startsWith('snapshot.')) partialIsNotHealthy(ctx, 'mode-handoff-copy')
    await ctx.start()
  }
  await until('CDC handoff snapshot completes', async () => (await ctx.activity()).some(r => !known.has(r.id) && r.kind === 'snapshot' && r.status === 'completed') && (await ctx.status()).state === 'streaming')
  await ctx.stop()
  const state = ctx.durable('cdc-handoff')
  ctx.check('handoff:has-new-gtid-checkpoint', state.checkpoints[0]?.kind === 'gtid')
  await ctx.start()
}

/**
 * A row the stream brought to a table without a key is numbered by its place
 * in the log, billions past the copied ones. Polling takes the database over:
 * is the table still read, and are the ones after it?
 */
async function streamedThenPolled(ctx: Context) {
  const source = new Source(false, ['--gtid-mode=OFF', '--enforce-gtid-consistency=OFF'])
  try {
    await source.start()
    const subject = new Subject(ctx, 'nokey', 'cdc', source)
    await withSubject(ctx, subject, async () => {
      await subject.seedWith(`CREATE TABLE a_loose(n INT, body VARCHAR(20)); INSERT INTO a_loose VALUES(1,'one'),(2,'two'),(2,'two');
        CREATE TABLE z_after(id INT PRIMARY KEY, n INT); INSERT INTO z_after VALUES(1,0),(2,0)`)
      await subject.connectDatabase()
      await subject.ask('/snapshot', { force: false })
      const same = async () => {
        for (const query of ['SELECT n,body FROM a_loose ORDER BY n,body', 'SELECT id,n FROM z_after ORDER BY id'])
          if (exactDiff(await subject.rows(query), await subject.replicaRows(query))) return false
        return true
      }
      await until('the copy landed', async () => (await subject.status()).state === 'streaming', 60_000)
      await subject.sql("INSERT INTO a_loose VALUES(3,'streamed')")
      await until('the row is streamed', same, 30_000)
      await subject.api(`${subject.path}/mode`, 'POST', { mode: 'polling' })
      // A cycle of the stream can still be reading. A change that a poll brings says that it is over.
      let wrong = await until('a poll ends', async () => {
        await subject.sql('UPDATE z_after SET n=n+1')
        await Bun.sleep(300)
        return (await subject.activity()).some(run => run.kind === 'polling' && run.status === 'completed')
      }, 30_000).then(() => '', String)
      if (!wrong) {
        await subject.sql("INSERT INTO a_loose VALUES(4,'polled'); DELETE FROM a_loose WHERE n=2 LIMIT 1")
        wrong = await until('polling brought the changes', same, 30_000).then(() => '', String)
      }
      ctx.check('handoff:a-keyless-table-is-polled-after-the-stream', !wrong, wrong)
    })
  } finally { await source.close() }
}

/** crates/pintail-api/src/supervisor.rs:197: polling checkpoints cannot resume CDC; handoff takes a fresh snapshot. */
export const modeScenarios: Scenario[] = [
  { slug: 'mode-cdc-poll-cdc', area: 'mode', promise: 'crates/pintail-api/src/supervisor.rs: polling handoff', run: async ctx => {
    await handoff(ctx)
    ctx.check('handoff:automatic-event', ctx.events.some(e => /resync.auto/.test(e) && /handoff/.test(e)))
  } },
  { slug: 'mode-streamed-then-polled', area: 'operator', promise: 'crates/pintail-poll/src/lib.rs: a table without a key is read by its rows and not by their numbers', run: streamedThenPolled },
  { slug: 'mode-handoff-abort', area: 'mode', promise: 'crates/pintail-api/src/supervisor.rs: interrupted handoff', run: ctx => handoff(ctx, 'supervisor.handoff.after_begin') },
  { slug: 'mode-handoff-snapshot-abort', area: 'mode', promise: 'crates/pintail-api/src/supervisor.rs: interrupted snapshot recovery', run: ctx => handoff(ctx, 'snapshot.chunk.after_ingest@2') },
  { slug: 'mode-poll-during-cdc-lag', area: 'mode', promise: 'crates/pintail-api/src/supervisor.rs: fresh handoff preserves polling-era writes', run: async ctx => {
    await ctx.stop()
    const before = ctx.commits
    await until('writes accumulate while replica is down', async () => ctx.commits >= before + 10)
    await ctx.start()
    await handoff(ctx)
  } },
]
