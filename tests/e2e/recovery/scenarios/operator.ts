import { operatorApi, until, type Context, type Scenario } from '../harness'
import { partialIsNotHealthy } from './purge'

export async function post(ctx: Context, suffix: string) {
  const deadline = Date.now() + 60_000
  while (true) {
    try { await operatorApi(ctx, `${ctx.path}${suffix}`, { method: 'POST' }); return }
    catch (error) {
      if (!String(error).includes('HTTP 409:') || Date.now() >= deadline) throw error
      // Wait for the competing job to yield, never repeat an accepted reset.
      await Bun.sleep(100)
    }
  }
}
/** docs/limitations.md:245 and :473; supervisor.rs:48: explicit repair is separate from automatic recovery. */
export const operatorScenarios: Scenario[] = [
  { slug:'operator-paused-table-is-stale',area:'operator',promise:'crates/pintail-api/src/outage.rs: a paused table that missed writes is incomplete',run:async ctx=>{
    const standing = async () => (await ctx.status() as unknown as { replication: { caught_up: boolean; watermark: string; incomplete_tables: number; paused_tables: number } }).replication
    await post(ctx,'/tables/ledger/pause')
    const before = ctx.commits
    await until('writes pass the paused table over',async()=>ctx.commits>before+20)
    await until('a cycle reaches the end of the log around the paused table',async()=>{
      const now=await standing(); return now.paused_tables===1&&now.watermark==='reached' })
    const now = await standing()
    ctx.check('operator:paused-table-is-incomplete',now.incomplete_tables===1&&!now.caught_up,JSON.stringify(now))
    await post(ctx,'/tables/ledger/resume')
    await ctx.stopChurn()
    await ctx.converge('resumed')
    await until('caught up once the table is recopied',async()=>(await standing()).caught_up)
    await ctx.startChurn()
  } },
  { slug:'operator-recopied-parent-sweeps-children',area:'operator',promise:'crates/pintail-api/src/snapshot.rs: a recopied parent leaves its children owed a sweep',run:async ctx=>{
    await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16));
      CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NOT NULL, KEY(basket_id),
        CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE);
      CREATE TABLE basket_tags(basket_id BIGINT NOT NULL, n INT NOT NULL, tag VARCHAR(16), PRIMARY KEY(basket_id,n),
        CONSTRAINT tag_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE ON UPDATE CASCADE);
      INSERT INTO baskets VALUES(1,'a'),(2,'b'); INSERT INTO basket_lines VALUES(1,1); INSERT INTO basket_tags VALUES(1,1,'gone'),(2,1,'moved')`)
    await ctx.stopChurn()
    await ctx.converge('cascade-tables')
    const standing = async () => (await ctx.status() as unknown as { replication: { caught_up: boolean; pending_repair_tables: number } }).replication
    const swept = () => ctx.pollStates().find(s=>s.table_name==='basket_lines')?.last_reconcile_at
    const held = async (table: string) => (await ctx.replicaRows(`SELECT id FROM ${table} WHERE id=1`)).length === 1
    // The first pass of a process sweeps every child by itself.
    const before = swept()
    await until('the children had their first sweep',async()=>!!swept()&&swept()!==before)
    // The copy waits for these locks before it captures its position, so the
    // delete always falls between the last cycle and the copy.
    await ctx.sql('LOCK TABLES baskets WRITE, basket_lines WRITE, basket_tags WRITE')
    await post(ctx,'/tables/baskets/resync')
    await ctx.sql("DELETE FROM baskets WHERE id=1; UPDATE baskets SET id=5 WHERE id=2; UNLOCK TABLES")
    await until('the parent is recopied without the row',async()=>
      (await ctx.status()).tables.some(t=>t.name==='baskets'&&t.state==='streaming')&&!await held('baskets'))
    let witnesses = 0
    const wrong: string[] = []
    const deadline = Date.now() + 60_000
    while (await held('basket_lines') && Date.now() < deadline) {
      const now = await standing()
      if (await held('basket_lines')) { witnesses++; if (now.caught_up) wrong.push(JSON.stringify(now)) }
      await Bun.sleep(50)
    }
    ctx.check('operator:stale-child-witnessed',witnesses>0,`${witnesses} samples`)
    ctx.check('operator:stale-child-is-not-caught-up',wrong.length===0,`${wrong.length}/${witnesses}: ${wrong[0] ?? ''}`)
    ctx.check('operator:stale-child-is-swept',!await held('basket_lines'),`${witnesses} samples`)
    await until('caught up once the sweep has run',async()=>(await standing()).caught_up)
    // Caught up means it: the child whose own key moved is here under its new one.
    ctx.check('operator:moved-child-is-fetched',(await ctx.replicaRows('SELECT tag FROM basket_tags WHERE basket_id=5')).length===1)
    await ctx.startChurn()
  } },
  { slug:'operator-parent-copied-far-ahead',area:'operator',promise:'crates/pintail-api/src/supervisor.rs: a pass waits for the stream to pass the copy of the parent',run:async ctx=>{
    await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16)); INSERT INTO baskets VALUES(1,'a'),(2,'b'),(3,'c');
      CREATE TABLE basket_tags(basket_id BIGINT NOT NULL, n INT NOT NULL, tag VARCHAR(16), PRIMARY KEY(basket_id,n),
        CONSTRAINT tag_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE ON UPDATE CASCADE);
      CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NOT NULL, KEY(basket_id),
        CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE);
      CREATE TABLE backlog(id BIGINT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(64));
      INSERT INTO basket_tags VALUES(1,1,'stays'),(2,1,'moves'); INSERT INTO basket_lines VALUES(1,1)`)
    await ctx.stopChurn()
    await ctx.converge('baskets')
    // A pass every second, so that many are due while the stream is behind.
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'cdc',keyless_policy:'auto_resync',poll_interval_seconds:1,reconcile_interval_seconds:1}})
    await ctx.stop()
    // More than several cycles may read, then children, then their parents' end.
    const values = Array.from({ length: 200 }, () => "('written while the replica was down')").join(',')
    for (let sent = 0; sent < 3000; sent += 100) await ctx.sql(Array.from({ length: 100 }, () => `INSERT INTO backlog(value) VALUES ${values}`).join(';'))
    await ctx.sql(`INSERT INTO basket_tags VALUES(2,2,'late'); INSERT INTO basket_lines VALUES(3,3);
      UPDATE baskets SET id=5 WHERE id=2; DELETE FROM baskets WHERE id=3`)
    ctx.env.PINTAIL_CYCLE_BUDGET_MS = '100'
    await ctx.start()
    await post(ctx,'/tables/baskets/resync')
    await ctx.diagnostic(/table=baskets rows=2 .*resnapshot completed/)
    const standing = async () => (await ctx.status() as unknown as { replication: { caught_up: boolean } }).replication
    const rows = async () => [
      ...(await ctx.replicaRows('SELECT basket_id, n FROM basket_tags ORDER BY basket_id, n')).map(row => row.join('-')),
      ...(await ctx.replicaRows('SELECT id FROM basket_lines ORDER BY id')).map(row => `line ${row[0]}`)].join()
    const exact = '1-1,5-1,5-2,line 1'
    const wrong: string[] = []
    // Until the stream has read it all and the passes have run.
    const deadline = Date.now() + 120_000
    while (Date.now() < deadline) {
      const { caught_up } = await standing()
      const now = await rows()
      if (caught_up && now !== exact) wrong.push(now)
      if (caught_up) break
      await Bun.sleep(50)
    }
    const behind = ctx.logLines(/supervisor cycle .*watermark=Behind/).length
    ctx.check('operator:several-cycles-behind-the-copy',behind >= 3,`${behind} cycles`)
    ctx.check('operator:never-caught-up-while-wrong',wrong.length===0,wrong[0])
    ctx.check('operator:no-older-change-over-the-repair',await rows()===exact,await rows())
    delete ctx.env.PINTAIL_CYCLE_BUDGET_MS
    await ctx.restart()
    await ctx.startChurn()
  } },
  { slug:'cdc-parent-created-in-the-backlog',area:'operator',promise:'crates/pintail-cdc/src/lib.rs: the children of a table the stream copies are owed their repair',run:async ctx=>{
    await ctx.sql(`CREATE TABLE basket_lines(id BIGINT PRIMARY KEY, basket_id BIGINT NULL, KEY(basket_id));
      CREATE TABLE backlog(id BIGINT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(64)); INSERT INTO basket_lines VALUES(1,NULL)`)
    await ctx.stopChurn()
    await ctx.converge('older-children')
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'cdc',keyless_policy:'auto_resync',poll_interval_seconds:1,reconcile_interval_seconds:1}})
    await ctx.stop()
    // The parent is copied at the first statement as it is after the last.
    await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY);
      ALTER TABLE basket_lines ADD CONSTRAINT line_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE`)
    const values = Array.from({ length: 200 }, () => "('written while the replica was down')").join(',')
    for (let sent = 0; sent < 3000; sent += 100) await ctx.sql(Array.from({ length: 100 }, () => `INSERT INTO backlog(value) VALUES ${values}`).join(';'))
    await ctx.sql(`INSERT INTO baskets VALUES(7),(8); INSERT INTO basket_lines VALUES(7,7),(8,8); DELETE FROM baskets WHERE id=7`)
    ctx.env.PINTAIL_CYCLE_BUDGET_MS = '100'
    await ctx.start()
    const caughtUp = async () => (await ctx.status() as unknown as { replication: { caught_up: boolean } }).replication.caught_up
    const rows = async () => (await ctx.replicaRows('SELECT id FROM basket_lines ORDER BY id')).join()
    const deadline = Date.now() + 120_000
    while (!await caughtUp() && Date.now() < deadline) await Bun.sleep(50)
    const seen = await rows()
    const behind = ctx.logLines(/supervisor cycle .*watermark=Behind/).length
    ctx.check('cdc:several-cycles-behind-the-copy',behind >= 3,`${behind} cycles`)
    ctx.check('cdc:caught-up-without-the-deleted-parents-child',seen==='1,8',seen)
    delete ctx.env.PINTAIL_CYCLE_BUDGET_MS
    await ctx.restart()
    await ctx.startChurn()
  } },
  { slug:'operator-killed-child-compare-is-owed',area:'operator',promise:'crates/pintail-poll/src/cascade.rs: a full compare of a child stays queued until it has ended',run:async ctx=>{
    const rows = 200_000
    await ctx.sql(`CREATE TABLE baskets(id BIGINT PRIMARY KEY, label VARCHAR(16)); INSERT INTO baskets VALUES(1,'a'),(2,'b');
      CREATE TABLE basket_tags(basket_id BIGINT NOT NULL, n INT NOT NULL, tag VARCHAR(16), PRIMARY KEY(basket_id,n),
        CONSTRAINT tag_basket FOREIGN KEY(basket_id) REFERENCES baskets(id) ON DELETE CASCADE ON UPDATE CASCADE);
      INSERT INTO basket_tags WITH RECURSIVE d(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM d WHERE n<9)
        SELECT 1,a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n,'tag' FROM d a CROSS JOIN d b CROSS JOIN d c CROSS JOIN d e CROSS JOIN d f CROSS JOIN d g
        WHERE a.n+10*b.n+100*c.n+1000*e.n+10000*f.n+100000*g.n < ${rows - 2};
      INSERT INTO basket_tags VALUES(2,1,'moved'),(2,2,'moved')`)
    await ctx.stopChurn()
    const tags = async (where: string) => Number((await ctx.replicaRows(`SELECT COUNT(*) FROM basket_tags WHERE ${where}`).catch(() => [[-1]]))[0]?.[0])
    await until('the child is mirrored',async()=>await tags('basket_id>0')===rows)
    // The key moves between the stream's position and the parent's copy.
    await ctx.sql('LOCK TABLES baskets WRITE, basket_tags WRITE')
    await post(ctx,'/tables/baskets/resync')
    await ctx.sql('UPDATE baskets SET id=5 WHERE id=2; UNLOCK TABLES')
    const started = /table=basket_tags compares up to/, ended = /table=basket_tags compared \d+ rows/
    const deadline = Date.now() + 60_000
    while (!ctx.logLines(started).length && Date.now() < deadline) await Bun.sleep(2)
    // SIGKILL: it had begun, and had not ended.
    await ctx.stop()
    ctx.check('operator:killed-in-the-compare',ctx.logLines(started).length>0&&ctx.logLines(ended).length===0)
    await ctx.start()
    await until('the compare has ended in the next process',async()=>ctx.logLines(ended).length>0).catch(()=>{})
    ctx.check('operator:compare-was-still-owed',ctx.logLines(ended).length>0)
    ctx.check('operator:moved-rows-are-here',await tags('basket_id=5')===2&&await tags('basket_id=2')===0&&await tags('basket_id>0')===rows)
    await ctx.startChurn()
  } },
  { slug:'operator-poll-keyless-schema-quarantine',area:'operator',mode:'polling',promise:'crates/pintail-api/src/supervisor.rs: quarantine contains schema drift to one table',run:async ctx=>{
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'polling',keyless_policy:'quarantine',poll_interval_seconds:1,reconcile_interval_seconds:5}})
    await ctx.sql('ALTER TABLE audit MODIFY payload VARCHAR(128)')
    await until('keyless schema drift quarantined',async()=> (await ctx.status()).tables.some(t=>t.name==='audit'&&t.state==='needs_resync'))
    await ctx.sql("INSERT INTO accounts VALUES(800000,'quarantine-witness',1.00,NOW(6))")
    await until('healthy table continues while keyless table awaits repair',async()=>
      String((await ctx.replicaRows('SELECT id FROM accounts WHERE id=800000'))[0]?.[0])==='800000')
    ctx.check('quarantine:healthy-table-continues', (await ctx.status()).tables.some(t=>t.name==='audit'&&t.state==='needs_resync'))
    await ctx.restart('snapshot.chunk.after_ingest')
    await post(ctx,'/tables/audit/resync')
    await ctx.fired('snapshot.chunk.after_ingest')
    partialIsNotHealthy(ctx,'operator-poll-keyless-copy','table')
    await ctx.start()
    await until('interrupted keyless polling copy resumes automatically',async()=> (await ctx.status()).tables.some(t=>t.name==='audit'&&t.state==='polling'))
    ctx.check('operator:interrupted-copy-resumes-without-repost',true)
  } },
  { slug:'operator-resync-table-abort',area:'operator',promise:'docs/limitations.md: quarantined keyless table requires generation rebuild',run:async ctx=>{
    await operatorApi(ctx, ctx.path, {method:'PUT',body:{name:ctx.schema,mode:'cdc',keyless_policy:'quarantine',poll_interval_seconds:1,reconcile_interval_seconds:5}})
    await ctx.sql("UPDATE audit SET payload='quarantine' WHERE kind='seed'")
    await until('audit quarantined', async()=> (await ctx.status()).tables.some(t=>t.name==='audit'&&t.state==='needs_resync'))
    await ctx.restart('snapshot.chunk.after_ingest')
    await post(ctx,'/tables/audit/resync')
    await ctx.fired('snapshot.chunk.after_ingest')
    partialIsNotHealthy(ctx,'operator-table-copy','table')
    await ctx.start()
    await until('interrupted keyless CDC copy resumes automatically',async()=> (await ctx.status()).tables.some(t=>t.name==='audit'&&t.state==='streaming'))
    ctx.check('operator:interrupted-copy-resumes-without-repost',true)
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'cdc',keyless_policy:'auto_resync',poll_interval_seconds:1,reconcile_interval_seconds:5}})
  } },
  { slug:'operator-reset-abort',area:'operator',promise:'crates/pintail-api/src/snapshot.rs: reset and interrupted snapshot recovery',run:async ctx=>{
    await ctx.restart('snapshot.chunk.after_ingest@2')
    await post(ctx,'/reset')
    await ctx.fired('snapshot.chunk.after_ingest')
    partialIsNotHealthy(ctx,'operator-reset')
    await ctx.start()
  } },
  { slug:'operator-reconcile-abort',area:'operator',mode:'polling',promise:'crates/pintail-poll/src/lib.rs: reconciliation checkpoint follows WAL',run:async ctx=>{
    await until('all scheduled reconciliations completed', async()=>ctx.pollStates().length===3 && ctx.pollStates().every(t=>!!t.last_reconcile_at))
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'polling',keyless_policy:'auto_resync',poll_interval_seconds:60,reconcile_interval_seconds:3600}})
    await ctx.restart('poll.reconcile.before_state_commit')
    await post(ctx,'/tables/accounts/reconcile')
    await ctx.fired('poll.reconcile.before_state_commit')
    const state=ctx.durable('operator-reconcile')
    ctx.check('operator:reconcile-was-running',state.sync_runs.some(r=>r.kind==='reconcile'&&r.status==='running'))
    await ctx.start()
    await operatorApi(ctx,ctx.path,{method:'PUT',body:{name:ctx.schema,mode:'polling',keyless_policy:'auto_resync',poll_interval_seconds:1,reconcile_interval_seconds:5}})
  } },
]
