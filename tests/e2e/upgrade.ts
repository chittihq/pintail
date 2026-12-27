#!/usr/bin/env bun
/// The upgrade gate: a deployment written by a released image is opened by
/// the working tree's image, through the shipped docker-compose.yml, the way
/// an operator upgrades (PINTAIL_VERSION moves, `compose up` recreates).
///
/// Each arm is one origin release and one way of stopping it:
///
///   1. the origin mirrors an invented schema (every common type, keyless,
///      composite and foreign keys, ALTER history, rows still in the
///      memtable, a quarantined and a paused table), a polling source and a
///      local database, with keys, settings and members;
///   2. it is stopped (SIGTERM) or killed (SIGKILL) and the source moves on;
///   3. the new image starts on the same volume and must keep every login,
///      key and setting, resume from its checkpoint without a recopy, equal
///      MySQL row by row, and take new DDL and DML;
///   4. the origin is started again on the volume the new image wrote. It
///      may refuse or fail a table loudly; it may never answer wrong;
///   5. the new image starts once more and must equal MySQL again;
///   6. the documented rollback - the origin on a copy of the volume taken
///      before the upgrade - must converge on MySQL.
///
/// Run with: bun run upgrade.ts
///   PINTAIL_UPGRADE_FROM=0.1.7,0.1.8-rc4,0.1.8,0.1.9   released images to upgrade from
///   PINTAIL_UPGRADE_STOPS=term,kill        how the origin ends
///   PINTAIL_UPGRADE_IMAGE=<tag>            use a built image, do not build
///   PINTAIL_UPGRADE_ROWS=60000             rows in the bulk table
///   PINTAIL_UPGRADE_KEEP=1                 leave the containers standing
import { mkdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import mysql from 'mysql2/promise'
import { command, docker, dockerHost, publishedPort } from './lib'

const repository = resolve(import.meta.dir, '..', '..')
const IMAGE = 'ghcr.io/chittihq/pintail'
const nonce = `${process.pid.toString(36)}${Date.now().toString(36).slice(-4)}`
const ORIGINS = (process.env.PINTAIL_UPGRADE_FROM ?? '0.1.7,0.1.8-rc4,0.1.8,0.1.9').split(',')
const STOPS = (process.env.PINTAIL_UPGRADE_STOPS ?? 'term,kill').split(',') as Stop[]
const KEEP = process.env.PINTAIL_UPGRADE_KEEP === '1'
const OUT = resolve(process.env.PINTAIL_UPGRADE_OUT ?? join(repository, 'validate-out', 'upgrade'))
const MYSQL_NAME = `pintail-upgrade-mysql-${nonce}`
const EMAIL = 'admin@upgrade.test'
const PASSWORD = 'upgrade-gate-password'
const BULK_ROWS = Number(process.env.PINTAIL_UPGRADE_ROWS ?? 60_000)
const CONVERGE_MS = 60_000

type Stop = 'term' | 'kill'
type Status = 'PASS' | 'FAIL' | 'NOTE'
interface Check { arm: string; step: string; check: string; status: Status; detail?: string }
const checks: Check[] = []
const started = Date.now()
let host = '127.0.0.1'
let mysqlPort = 0

const text = (error: unknown) => (error instanceof Error ? error.message : String(error))

/// Every value as the bytes the server sent, so two engines are compared on
/// what a client receives and not on what a driver makes of it.
async function rowsOf(connection: mysql.Connection, sql: string): Promise<string[]> {
  const [rows] = await connection.query({
    sql,
    rowsAsArray: true,
    timeout: 60_000,
    typeCast: (field: { buffer(): Buffer | null }) => {
      const value = field.buffer()
      if (value === null) return 'NULL'
      const decoded = value.toString('utf8')
      return Buffer.from(decoded, 'utf8').equals(value) ? `'${decoded}'` : `0x${value.toString('hex')}`
    },
  } as mysql.QueryOptions)
  return (rows as unknown[][]).map((row) => row.join(' | '))
}

function difference(expected: string[], actual: string[]): string | undefined {
  if (expected.length !== actual.length) return `${expected.length} rows expected, ${actual.length} answered`
  const at = expected.findIndex((row, index) => row !== actual[index])
  if (at < 0) return undefined
  const theirs = actual[at]!.split(' | ')
  const cells = expected[at]!.split(' | ').flatMap((cell, column) => cell === theirs[column] ? [] : [`column ${column + 1} expected ${cell.slice(0, 200)} got ${theirs[column]?.slice(0, 200)}`])
  return `row ${at} (${theirs[0]}): ${cells.join('; ')}`
}

/// The mirrored tables: how each is read whole, in an order both sides agree
/// on. A keyless table has none, so its rows are compared as a multiset.
const TABLES: Record<string, { read: string; multiset?: boolean }> = {
  every_type: { read: 'SELECT * FROM every_type ORDER BY id' },
  catalog: { read: 'SELECT * FROM catalog ORDER BY id' },
  accounts: { read: 'SELECT * FROM accounts ORDER BY id' },
  orders: { read: 'SELECT * FROM orders ORDER BY id' },
  order_lines: { read: 'SELECT * FROM order_lines ORDER BY order_id, line_no' },
  tags: { read: 'SELECT * FROM tags ORDER BY scope, name' },
  journal: { read: 'SELECT * FROM journal', multiset: true },
  altered: { read: 'SELECT * FROM altered ORDER BY id' },
  readings: {
    read: `SELECT id DIV 500, COUNT(*), SUM(CRC32(CONCAT_WS('#', id, sensor, value, note, taken_at))),
             SUM(value), MIN(taken_at), MAX(note) FROM readings GROUP BY id DIV 500 ORDER BY 1`,
  },
}
const POLLED: typeof TABLES = {
  stock: { read: 'SELECT * FROM stock ORDER BY id' },
  prices: { read: 'SELECT * FROM prices ORDER BY sku, region' },
}

/// Read against tables the source never touches again, so their answers must
/// be the ones the origin gave.
const SETTLED_QUERIES = [
  'SELECT kind, COUNT(*), SUM(price), AVG(price), MIN(added_on), MAX(added_on) FROM catalog GROUP BY kind ORDER BY kind',
  "SELECT id, JSON_EXTRACT(spec, '$.size'), JSON_UNQUOTE(JSON_EXTRACT(spec, '$.color')) FROM catalog ORDER BY id",
  "SELECT flags, COUNT(*) FROM catalog WHERE kind <> 'b' GROUP BY flags ORDER BY flags",
  'SELECT DATE_FORMAT(added_on, "%Y-%m"), SUM(price * 3) FROM catalog GROUP BY 1 ORDER BY 1',
  "SELECT c.id, (SELECT COUNT(*) FROM catalog d WHERE d.kind = c.kind AND d.id <= c.id) FROM catalog c ORDER BY c.id",
  "SELECT id, title FROM catalog WHERE title = 'ÉCLAIR 1' OR title LIKE 'naïve%' ORDER BY id",
  'SELECT id, kind, RANK() OVER (PARTITION BY kind ORDER BY price DESC, id) FROM catalog ORDER BY id',
]
/// Read against the moving tables, so MySQL is what they are held to.
const LIVE_QUERIES = [
  `SELECT a.region, COUNT(*), SUM(l.qty * l.unit_price) FROM accounts a JOIN orders o ON o.account_id = a.id
     JOIN order_lines l ON l.order_id = o.id GROUP BY a.region ORDER BY a.region`,
  'SELECT a.id, COUNT(o.id) FROM accounts a LEFT JOIN orders o ON o.account_id = a.id GROUP BY a.id ORDER BY a.id',
  'SELECT state, COUNT(*), MAX(placed_at) FROM orders GROUP BY state ORDER BY state',
  'SELECT sensor, COUNT(*), SUM(value), MIN(value), MAX(value) FROM readings GROUP BY sensor ORDER BY sensor',
  `SELECT id, value, note FROM readings WHERE id IN (1, 2, ${BULK_ROWS - 1}, ${BULK_ROWS}, ${BULK_ROWS + 1}) ORDER BY id`,
  'SELECT COUNT(DISTINCT note), COUNT(note) FROM readings WHERE taken_at >= "2026-02-01"',
]

const EVERY_TYPE = `CREATE TABLE every_type (
  id BIGINT UNSIGNED NOT NULL PRIMARY KEY,
  t TINYINT, tu TINYINT UNSIGNED, s SMALLINT, m MEDIUMINT, mu MEDIUMINT UNSIGNED, i INT, iu INT UNSIGNED,
  b BIGINT, bu BIGINT UNSIGNED, flag BOOLEAN, bits BIT(12),
  d DECIMAL(10,2), dw DECIMAL(38,10), du DECIMAL(12,4) UNSIGNED, f FLOAT, g DOUBLE,
  da DATE, dt DATETIME, dt6 DATETIME(6), ts TIMESTAMP(3) NULL, tm TIME(2), y YEAR,
  c CHAR(8), v VARCHAR(80), vb VARCHAR(80) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin,
  vu VARCHAR(80) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci, tx TEXT, ltx LONGTEXT,
  bn BINARY(6), vbn VARBINARY(20), bl BLOB,
  e ENUM('small','medium','large'), st SET('a','b','c','d'), j JSON
) DEFAULT CHARSET utf8mb4 COLLATE utf8mb4_0900_ai_ci`

function everyType(id: number): string {
  if (id % 7 === 0) return `(${id}${', NULL'.repeat(34)})`
  const sign = id % 2 ? 1 : -1
  const day = String(1 + (id % 28)).padStart(2, '0')
  return `(${id}, ${sign * (id % 128)}, ${id % 256}, ${sign * id * 17}, ${sign * id * 4001}, ${id * 9001}, ${sign * id * 1000003},
    ${id * 2000003}, ${sign * 9007199254740993}, 18446744073709551${600 + (id % 15)}, ${id % 2}, b'${(id % 4096).toString(2)}',
    ${sign * id}.${String(id % 100).padStart(2, '0')}, ${sign}234567890123456789012345678.0123456789, ${id}.5678,
    ${sign * id}.25, ${sign * id}.1e-3, '20${10 + (id % 20)}-0${1 + (id % 9)}-${day}', '2026-01-${day} 12:34:56',
    '2026-01-${day} 01:02:03.${String(id * 7919).padStart(6, '0').slice(-6)}', '2026-06-${day} 08:00:00.123',
    '${sign < 0 ? '-' : ''}${id % 800}:15:30.25', ${1950 + (id % 150)}, 'c${id}', 'Ünïcode 🦆 ${id}  ', 'CaSe${id}', 'straße ${id}',
    REPEAT('text ${id} ', ${1 + (id % 40)}), REPEAT('x', ${id * 300}), X'00FF${(id % 256).toString(16).padStart(2, '0')}0000',
    X'${'00ff80'.repeat(1 + (id % 5))}', X'${(id % 256).toString(16).padStart(2, '0')}00deadbeef', ${1 + (id % 3)}, ${id % 16},
    '{"id": ${id}, "nested": {"list": [1, 2.50, null, true], "text": "ü\\\\"q"}, "big": 1e14}')`
}

/// Named, because later rounds run after columns were added and dropped.
const TYPE_COLUMNS = 'id,t,tu,s,m,mu,i,iu,b,bu,flag,bits,d,dw,du,f,g,da,dt,dt6,ts,tm,y,c,v,vb,vu,tx,ltx,bn,vbn,bl,e,st,j'
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => from + index)

const reading = (id: number, salt = 0) =>
  `(${id}, 'sensor-${id % 9}', ${((id * 7919 + salt) % 100_003) - 50_000}.${String(id % 1000).padStart(3, '0')}, ` +
  `${id % 11 ? `'note ${(id + salt) % 500}'` : 'NULL'}, '2026-0${1 + (id % 6)}-${String(1 + (id % 28)).padStart(2, '0')} 0${id % 10}:00:00.5')`

async function seedSource(source: mysql.Connection, main: string, polled: string) {
  const run = (sql: string) => source.query(sql)
  await run(`CREATE DATABASE ${main}; CREATE DATABASE ${polled}; USE ${main}`)
  await run(EVERY_TYPE)
  await run(`INSERT INTO every_type VALUES ${range(1, 60).map(everyType).join(',')}`)
  await run(`CREATE TABLE catalog (id INT PRIMARY KEY, title VARCHAR(60), kind ENUM('b','a','c'), flags SET('x','y','z'),
    price DECIMAL(9,3), added_on DATE, spec JSON)`)
  await run(`INSERT INTO catalog VALUES ${range(1, 200)
    .map((id) => `(${id}, '${id % 3 ? 'éclair' : 'naïve'} ${id}', ${1 + (id % 3)}, ${id % 8}, ${id}.${id % 10}25,
      '2025-${String(1 + (id % 12)).padStart(2, '0')}-15', '{"size": ${id % 5}, "color": "c${id % 4}"}')`).join(',')}`)
  await run(`CREATE TABLE accounts (id INT PRIMARY KEY, region VARCHAR(20), email VARCHAR(60) UNIQUE, credit DECIMAL(12,2))`)
  await run(`CREATE TABLE orders (id BIGINT PRIMARY KEY, account_id INT, state ENUM('open','paid','void'), placed_at DATETIME(6),
    CONSTRAINT o_a FOREIGN KEY (account_id) REFERENCES accounts(id) ON DELETE SET NULL)`)
  await run(`CREATE TABLE order_lines (order_id BIGINT, line_no SMALLINT, sku VARCHAR(20), qty INT, unit_price DECIMAL(10,2),
    PRIMARY KEY (order_id, line_no), CONSTRAINT l_o FOREIGN KEY (order_id) REFERENCES orders(id) ON DELETE RESTRICT)`)
  await run(`INSERT INTO accounts VALUES ${range(1, 40).map((id) => `(${id}, 'region ${id % 4}', 'user${id}@shop.test', ${id * 11}.50)`).join(',')}`)
  await run(`INSERT INTO orders VALUES ${range(1, 500)
    .map((id) => `(${id}, ${1 + (id % 40)}, ${1 + (id % 3)}, '2026-03-01 10:00:00.${String(id).padStart(6, '0')}')`).join(',')}`)
  await run(`INSERT INTO order_lines VALUES ${range(1, 500)
    .flatMap((id) => range(1, 1 + (id % 3)).map((line) => `(${id}, ${line}, 'sku-${(id * line) % 50}', ${line * 2}, ${id % 90}.99)`)).join(',')}`)
  await run(`CREATE TABLE tags (scope VARCHAR(20) COLLATE utf8mb4_bin, name VARCHAR(40), weight DOUBLE, PRIMARY KEY (scope, name))`)
  await run(`INSERT INTO tags VALUES ('A','one',1.5),('a','one',2.5),('a','Zwei',0.1),('b','drei',NULL)`)
  await run(`CREATE TABLE journal (at DATETIME, line VARCHAR(100), amount DECIMAL(8,2))`)
  await run(`INSERT INTO journal VALUES ${range(1, 300).map((id) => `('2026-01-01 00:00:00', 'line ${id % 90}', ${id % 7}.10)`).join(',')}`)
  await run(`CREATE TABLE keyless_held (a INT, b VARCHAR(20)); INSERT INTO keyless_held VALUES (1,'x'),(2,'y'),(2,'y')`)
  await run(`CREATE TABLE held_still (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO held_still VALUES (1,'one'),(2,'two')`)
  await run(`CREATE TABLE altered (id INT PRIMARY KEY, first_name VARCHAR(20), doomed INT, amount INT)`)
  await run(`INSERT INTO altered VALUES ${range(1, 50).map((id) => `(${id}, 'n${id}', ${id}, ${id * 3})`).join(',')}`)
  await run(`CREATE TABLE wide_doubles (id INT PRIMARY KEY, j JSON); INSERT INTO wide_doubles VALUES (1, '{"n": 1e20}'), (2, '[4350000000000000.0, 1.5e-9]')`)
  await run(`CREATE TABLE unfilled (id INT PRIMARY KEY); INSERT INTO unfilled VALUES (1), (2), (3)`)
  await run(`CREATE TABLE readings (id INT PRIMARY KEY, sensor VARCHAR(20), value DECIMAL(12,3), note VARCHAR(30), taken_at DATETIME(1),
    KEY by_sensor (sensor))`)
  for (let from = 1; from <= BULK_ROWS; from += 5_000) {
    await run(`INSERT INTO readings VALUES ${range(from, Math.min(from + 4_999, BULK_ROWS)).map((id) => reading(id)).join(',')}`)
  }
  await run(`USE ${polled}`)
  await run(`CREATE TABLE stock (id INT PRIMARY KEY AUTO_INCREMENT, item VARCHAR(30), qty INT,
    updated_at TIMESTAMP(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6), KEY (updated_at))`)
  await run(`INSERT INTO stock (item, qty) VALUES ${range(1, 300).map((id) => `('item ${id}', ${id})`).join(',')}`)
  await run(`CREATE TABLE prices (sku VARCHAR(20), region CHAR(2), price DECIMAL(10,4), PRIMARY KEY (sku, region))`)
  await run(`INSERT INTO prices VALUES ${range(1, 50).map((id) => `('sku-${id}', 'EU', ${id}.1234), ('sku-${id}', 'US', ${id}.5)`).join(',')}`)
  await run(`USE ${main}`)
}

/// Schema history and changes a stream has to apply, ending in small writes
/// that stay in the memtable and the write-ahead log.
async function liveHistory(source: mysql.Connection, polled: string) {
  const run = (sql: string) => source.query(sql)
  await run(`ALTER TABLE altered ADD COLUMN level INT NOT NULL DEFAULT 5`)
  await run(`INSERT INTO altered (id, first_name, doomed, amount, level) VALUES (51, 'after add', 1, 1, 9)`)
  await run(`ALTER TABLE altered RENAME COLUMN first_name TO given_name`)
  await run(`ALTER TABLE altered DROP COLUMN doomed`)
  await run(`ALTER TABLE altered MODIFY amount BIGINT, ADD COLUMN born DATETIME(6) NULL AFTER id`)
  await run(`INSERT INTO altered VALUES (52, '1999-12-31 23:59:59.999999', 'after all', 9007199254740993, 1)`)
  await run(`UPDATE altered SET level = 7 WHERE id % 5 = 0`)
  await run(`UPDATE readings SET value = value + 1, note = 'touched' WHERE id % 50 = 0; DELETE FROM readings WHERE id % 97 = 0`)
  await run(`CREATE TABLE added_later (id INT PRIMARY KEY, v JSON); INSERT INTO added_later VALUES (1, '[1, 2]')`)
  await run(`ALTER TABLE unfilled ADD COLUMN n INT NOT NULL, ADD COLUMN d DATE NOT NULL`)
  await run(`UPDATE keyless_held SET b = 'z' WHERE a = 2`)
  await run(`UPDATE ${polled}.stock SET qty = qty + 1 WHERE id <= 20; DELETE FROM ${polled}.stock WHERE id = 30`)
}

const memtableBurst = (round: number) => `
  UPDATE every_type SET v = 'burst ${round}', dt6 = '2026-07-0${round} 00:00:00.000001', j = '{"burst": ${round}}' WHERE id IN (${round}, ${round + 7}, 9);
  DELETE FROM every_type WHERE id = ${20 + round};
  INSERT INTO every_type (${TYPE_COLUMNS}) VALUES ${everyType(100 + round)};
  INSERT INTO accounts (id, region, email, credit) VALUES (${100 + round}, 'region new', 'new${round}@shop.test', 0);
  INSERT INTO orders VALUES (${1000 + round}, ${100 + round}, 'open', '2026-08-01 00:00:00.5');
  INSERT INTO order_lines VALUES (${1000 + round}, 1, 'sku-new', ${round}, 1.25);
  DELETE FROM order_lines WHERE order_id = ${10 + round}; DELETE FROM orders WHERE id = ${10 + round};
  DELETE FROM accounts WHERE id = ${30 + round};
  INSERT INTO tags VALUES ('burst', 'n${round}', ${round}.125);
  INSERT INTO journal VALUES ('2026-07-01 00:00:00', 'burst ${round}', ${round});
  INSERT INTO altered (id, given_name, amount, level) VALUES (${200 + round}, 'burst', ${round}, ${round});
  UPDATE readings SET note = 'burst ${round}' WHERE id BETWEEN ${round * 100} AND ${round * 100 + 20};
  INSERT INTO readings VALUES ${reading(BULK_ROWS + round, round)};
  INSERT INTO added_later VALUES (${1 + round}, '{"round": ${round}}')`

interface Activity { id: string; kind: string; status: string; table: string | null; started_at: string; error: string | null }
interface Table { name: string; state: string; rows: number; last_error: string | null; paused?: boolean }
interface Running { http: string; wire: number; container: string; ready: number }

class Arm {
  readonly name: string
  readonly project: string
  readonly main: string
  readonly polled: string
  readonly local: string
  readonly ports = { http: 0, wire: 0 }
  step = 'origin'
  token = ''
  ids: Record<string, string> = {}
  keys: Record<string, string> = {}
  source!: mysql.Connection
  running?: Running
  sampled: string[] = []
  constructor(readonly origin: string, readonly stop: Stop, readonly target: string) {
    this.name = `${origin}/${stop}`
    const slug = `${origin.replace(/[^a-z0-9]/g, '')}_${stop}`
    this.project = `pintail-upgrade-${slug.replace('_', '-')}-${nonce}`
    this.main = `up_${slug}`
    this.polled = `up_${slug}_polled`
    this.local = `up_${slug}_local`
  }
  get volume() { return `${this.project}_pintail-data` }
  get copy() { return `${this.project}-copy` }

  log(message: string) { console.log(`[upgrade +${((Date.now() - started) / 1000).toFixed(0)}s] ${this.name} ${this.step}: ${message}`) }
  record(check: string, failure?: string, status: Status = failure ? 'FAIL' : 'PASS') {
    checks.push({ arm: this.name, step: this.step, check, status, detail: failure })
    this.log(`${status} ${check}${failure ? ` - ${failure}` : ''}`)
  }
  async check(name: string, run: () => Promise<string | undefined | void>) {
    try { this.record(name, (await run()) || undefined) } catch (error) { this.record(name, text(error)) }
  }

  compose(version: string, ...args: string[]) {
    const child = Bun.spawn(['docker', 'compose', '--file', join(repository, 'docker-compose.yml'), '--project-name', this.project, ...args], {
      stdout: 'pipe', stderr: 'pipe',
      env: { ...process.env, PINTAIL_VERSION: version, PINTAIL_HTTP_PORT: String(this.ports.http), PINTAIL_WIRE_PORT: String(this.ports.wire) },
    })
    return Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]).then(([out, err, status]) => {
      if (status !== 0) throw new Error(`compose ${args.join(' ')} exited ${status}: ${err.trim()}`)
      return out.trim()
    })
  }

  /// Starts `version` on the arm's volume. Resolves once /health answers, or
  /// rejects with the container's own last words when it does not stay up.
  async start(version: string): Promise<Running> {
    const begun = Date.now()
    await this.compose(version, 'up', '--detach')
    const container = (await this.compose(version, 'ps', '--all', '--quiet', 'pintail')).split('\n')[0]!
    const attached = (await docker('inspect', '--format', '{{range $n, $_ := .NetworkSettings.Networks}}{{$n}}{{end}}', container)).stdout.trim()
    await docker('network', 'connect', attached || `${this.project}_default`, MYSQL_NAME).catch(() => undefined)
    for (;;) {
      const state = JSON.parse((await docker('inspect', '--format', '{{json .State}}', container)).stdout) as { Running: boolean; Restarting: boolean }
      const restarts = Number((await docker('inspect', '--format', '{{.RestartCount}}', container)).stdout)
      if (!state.Running || state.Restarting || restarts > 0) {
        const output = await docker('logs', '--tail', '30', container)
        await docker('stop', container).catch(() => undefined)
        throw new Error(`refused to start: ${`${output.stdout}\n${output.stderr}`.trim().split('\n').filter((line) => /error|newer|refus|panick/i.test(line)).slice(-2).join(' / ')}`)
      }
      const http = `http://${host}:${await publishedPort(container, 8080).catch(() => 0)}`
      if (await fetch(`${http}/health`, { signal: AbortSignal.timeout(2_000) }).then((response) => response.ok, () => false)) {
        this.running = { http, wire: await publishedPort(container, 3306), container, ready: Date.now() - begun }
        await Bun.sleep(3_000)
        const memory = (await docker('stats', '--no-stream', '--format', '{{.MemUsage}}', container)).stdout
        this.record(`${version === this.origin ? this.origin : 'the new release'} starts`, `/health after ${this.running.ready} ms, ${memory} three seconds later`, 'NOTE')
        return this.running
      }
      if (Date.now() - begun > 120_000) throw new Error('no /health answer within 120 s')
      await Bun.sleep(100)
    }
  }
  async end(how: Stop) {
    const container = this.running!.container
    const output = await docker('logs', container)
    writeFileSync(join(OUT, `${this.project}-${this.step.replaceAll(' ', '-')}.log`), `${output.stdout}\n${output.stderr}`)
    await docker(...(how === 'kill' ? ['kill', '--signal', 'KILL', container] : ['stop', '--time', '60', container]))
    this.running = undefined
  }
  copyVolume(from: string, to: string) {
    return docker('run', '--rm', '--user', '0', '--entrypoint', 'sh', '--volume', `${from}:/from:ro`, '--volume', `${to}:/to`,
      `${IMAGE}:${this.origin}`, '-c', 'find /to -mindepth 1 -delete && cp -a /from/. /to/ && chown --reference=/from /to')
  }

  async api<T>(path: string, body?: unknown, method = body === undefined ? 'GET' : 'POST', token = this.token): Promise<T> {
    const response = await fetch(`${this.running!.http}/api${path}`, {
      method, signal: AbortSignal.timeout(30_000),
      headers: { ...(token ? { Authorization: `Bearer ${token}` } : {}), ...(body === undefined ? {} : { 'Content-Type': 'application/json' }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    const answer = await response.text()
    if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${answer}`)
    return (answer ? JSON.parse(answer) : undefined) as T
  }
  async wire<T>(database: string, run: (connection: mysql.Connection) => Promise<T>): Promise<T> {
    const connection = await mysql.createConnection({ host, port: this.running!.wire, user: database, password: this.keys[database], database, connectTimeout: 10_000 })
    try { return await run(connection) } finally { connection.destroy() }
  }
  tables(database: string) { return this.api<Table[]>(`/tables?db=${this.ids[database]}`) }

  /// Waits until a table equals the source, and says how it still differs.
  async matches(database: string, read: string, multiset = false, patience = CONVERGE_MS): Promise<string | undefined> {
    const deadline = Date.now() + patience
    for (;;) {
      let found: string | undefined
      try {
        await this.source.query(`USE ${database}`)
        const expected = await rowsOf(this.source, read)
        const actual = await this.wire(database, (connection) => rowsOf(connection, read))
        found = multiset ? difference(expected.sort(), actual.sort()) : difference(expected, actual)
      } catch (error) { found = `error: ${text(error)}` } finally { await this.source.query(`USE ${this.main}`) }
      // An unreadable segment stays unreadable; only lag is worth waiting out.
      if (!found || Date.now() > deadline || /unsupported format version/.test(found)) return found
      await Bun.sleep(500)
    }
  }
  async everythingMatches(label: string) {
    const later: typeof TABLES = { ...TABLES, added_later: { read: 'SELECT * FROM added_later ORDER BY id' } }
    for (const [name, { read, multiset }] of Object.entries(later)) await this.check(`${label}: ${name} equals MySQL`, () => this.matches(this.main, read, multiset))
    for (const [name, { read }] of Object.entries(POLLED)) await this.check(`${label}: polled ${name} equals MySQL`, () => this.matches(this.polled, read))
    for (const [index, sql] of LIVE_QUERIES.entries()) await this.check(`${label}: live query ${index + 1} equals MySQL`, () => this.matches(this.main, sql))
  }

  async streaming(database: string) {
    const deadline = Date.now() + 600_000
    for (;;) {
      const status = await this.api<{ state: string }>(`/databases/${this.ids[database]}/snapshot/status`)
      if (['streaming', 'polling'].includes(status.state)) return
      if (Date.now() > deadline) throw new Error(`${database} is ${JSON.stringify(status).slice(0, 800)}`)
      await Bun.sleep(300)
    }
  }
  async register(name: string, mode: string, user = 'pintail') {
    const created = await this.api<{ id: string }>('/databases', { name, mode, dsn: `mysql://${user}:pintail@${MYSQL_NAME}:3306/${name}`, poll_interval_seconds: 2, reconcile_interval_seconds: 5 })
    this.ids[name] = created.id
    await this.api(`/databases/${created.id}/probe`)
    await this.api(`/databases/${created.id}/snapshot`, { force: false })
    await this.streaming(name)
  }
  async key(name: string) {
    this.keys[name] = (await this.api<{ secret: string }>(`/databases/${this.ids[name]}/api-keys`, { name: 'reader', scopes: ['query', 'read'] })).secret
  }

  /// What an operator configured, in a form two releases can be held to.
  async configuration(): Promise<Record<string, unknown>> {
    const databases = await this.api<Array<Record<string, unknown>>>('/databases')
    const kept = ['id', 'name', 'mode', 'keyless_policy', 'poll_interval_seconds', 'reconcile_interval_seconds', 'include_tables', 'exclude_tables', 'dsn']
    const certificate = await fetch(`${this.running!.http}/api/wire/certificate`, { headers: { Authorization: `Bearer ${this.token}` } })
    return {
      databases: databases.map((entry) => kept.map((field) => [field, entry[field]])).sort(),
      google: await this.api('/settings/oauth/google'),
      wire_hostnames: (await this.api<{ hostnames: string }>('/settings/wire-tls')).hostnames,
      wire_certificate: Bun.hash(await certificate.text()).toString(),
      members: await this.api('/workspaces/members'),
      invites: await this.api('/workspaces/invites'),
      keys: await Promise.all(Object.values(this.ids).map(async (id) =>
        (await this.api<Array<Record<string, unknown>>>(`/databases/${id}/api-keys`)).map(({ id: key, name, scopes }) => ({ key, name, scopes })))),
    }
  }
  settled() { return this.wire(this.main, async (connection) => { const all: string[][] = []; for (const sql of SETTLED_QUERIES) all.push(await rowsOf(connection, sql)); return all }) }
  localRows() { return this.wire(this.local, async (connection) => [...await rowsOf(connection, 'SELECT * FROM notes ORDER BY id'), ...await rowsOf(connection, 'SELECT kind, COUNT(*), SUM(score) FROM notes GROUP BY kind ORDER BY kind')]) }
  async activity(): Promise<Activity[]> {
    return (await Promise.all([this.main, this.polled].map((name) => this.api<Activity[]>(`/activity?db=${this.ids[name]}&limit=500`)))).flat()
  }

  async run() {
    this.source = await mysql.createConnection({ host, port: mysqlPort, user: 'root', password: 'pintail-root', multipleStatements: true })
    await seedSource(this.source, this.main, this.polled)

    // 1. The origin deployment.
    await this.start(this.origin)
    this.token = (await this.api<{ token: string }>('/auth/setup', { email: EMAIL, password: PASSWORD })).token
    await this.api('/settings/wire-tls', { hostnames: 'warehouse.shop.test' }, 'PUT').catch((error) => this.record('origin takes wire-tls settings', text(error), 'NOTE'))
    await this.api('/settings/oauth/google', { enabled: true, client_id: 'client.apps.test', client_secret: 'kept-secret', public_url: 'https://warehouse.shop.test' }, 'PUT')
      .catch((error) => this.record('origin takes google settings', text(error), 'NOTE'))
    await this.api('/workspaces/invites', { email: 'reader@upgrade.test', role: 'viewer' }).catch((error) => this.record('origin takes an invite', text(error), 'NOTE'))
    // The certificate follows the new hostname at the next start.
    await this.end('term')
    await this.start(this.origin)
    await this.register(this.main, 'cdc')
    await this.register(this.polled, 'polling')
    this.ids[this.local] = (await this.api<{ id: string }>('/databases/local', { name: this.local })).id
    for (const name of [this.main, this.polled, this.local]) await this.key(name)
    await this.api(`/databases/${this.ids[this.main]}/tables/held_still/pause`, {})
    await this.wire(this.local, async (connection) => {
      await connection.query('CREATE TABLE notes (id BIGINT NOT NULL PRIMARY KEY, kind VARCHAR(20), score DECIMAL(10,2), at DATETIME)')
      await connection.query(`INSERT INTO notes VALUES ${range(1, 200).map((id) => `(${id}, 'k${id % 5}', ${id}.25, '2026-02-02 02:02:02')`).join(',')}`)
    })
    await liveHistory(this.source, this.polled)
    await this.source.query(`UPDATE held_still SET v = 'moved' WHERE id = 1`)
    await this.everythingMatches('before')
    // Written last, so they are in the memtable and the log, not a segment.
    await this.source.query(memtableBurst(1))
    await this.check('before: the last writes arrive', () => this.matches(this.main, TABLES.every_type!.read))
    await this.check('before: the last bulk writes arrive', () => this.matches(this.main, TABLES.readings!.read))
    const answers = await this.settled()
    const localRows = await this.localRows()
    const configuration = await this.configuration()
    const states = Object.fromEntries((await this.tables(this.main)).map((table) => [table.name, table.state]))
    const paused = (await this.tables(this.main)).filter((table) => table.paused).map((table) => table.name)
    this.record('origin state', `${JSON.stringify(states)} paused=${paused}`, 'NOTE')
    const seen = new Set((await this.activity()).map((run) => run.id))

    // 2. It ends, in the middle of writes when it is killed.
    if (this.stop === 'kill') {
      const burst = this.source.query(memtableBurst(2))
      await Bun.sleep(150)
      await this.end('kill')
      await burst
    } else {
      await this.source.query(memtableBurst(2))
      await this.end('term')
    }
    await docker('volume', 'create', this.copy)
    await this.copyVolume(this.volume, this.copy)
    await this.source.query(memtableBurst(3))
    await this.source.query(`ALTER TABLE accounts ADD COLUMN tier INT NOT NULL DEFAULT 3; UPDATE accounts SET tier = 4 WHERE id = 5;
      INSERT INTO ${this.polled}.stock (item, qty) VALUES ('while down', 1); UPDATE ${this.polled}.prices SET price = 9.9999 WHERE sku = 'sku-7'`)

    // 3. The upgrade.
    this.step = 'upgraded'
    await this.start(this.target)
    await this.verifyUpgraded(configuration, answers, localRows, states, paused, seen)
    const old = this.token
    await this.check('an administrator logs in', async () => { this.token = (await this.api<{ token: string }>('/auth/login', { email: EMAIL, password: PASSWORD })).token })
    await this.check('a session opened before the upgrade still works', async () => { await this.api('/databases', undefined, 'GET', old) })
    await this.newWork('upgraded')
    await this.waitForSegments()
    await this.everythingMatches('after the segment upgrade')

    // 4. Rollback on the volume the new release has written.
    await this.rollback('rollback in place')
    // 5. And forward again.
    this.step = 'forward again'
    await this.start(this.target)
    await this.everythingMatches('forward again')
    await this.check('local rows survive', async () => difference([...localRows, "'9001' | 'after upgrade' | '1.00' | NULL"].sort(), (await this.localRows()).filter((row) => !/^'after upgrade'/.test(row)).sort()))
    await this.defaultBehindTheOriginsCopy()
    await this.end('term')

    // The same, but rolled back before the background segment upgrade ran.
    this.step = 'restore the copy'
    await this.copyVolume(this.copy, this.volume)
    this.step = 'upgraded briefly'
    await this.start(this.target)
    await this.source.query(memtableBurst(5))
    await this.wire(this.local, (connection) => connection.query("INSERT INTO notes VALUES (9001, 'after upgrade', 1, NULL)"))
    await this.check('briefly: every_type equals MySQL', () => this.matches(this.main, TABLES.every_type!.read))
    await this.rollback('early rollback in place')
    this.step = 'forward after early rollback'
    await this.start(this.target)
    await this.everythingMatches('forward after early rollback')
    await this.end('term')

    // 6. The documented rollback.
    this.step = 'rollback on the copy'
    await this.copyVolume(this.copy, this.volume)
    await this.start(this.origin)
    await this.everythingMatches('origin on its copy')
    await this.check('settled answers are the origin\'s own', async () => { const now = await this.settled(); return now.map((rows, at) => difference(answers[at]!, rows)).find(Boolean) })
    await this.end('term')
  }

  /// The origin copies a table with its stream stopped, after the table's
  /// default changed: its fence lies past the default this release recorded,
  /// and the statements the stream then reads must not be judged by it. The
  /// table has a database and a user of its own, so that stopping its stream
  /// leaves the other databases and arms alone.
  async defaultBehindTheOriginsCopy() {
    const database = `${this.main}_fx`
    const user = `fx_${this.main}`.slice(0, 32)
    const table = 'SELECT id, HEX(c) FROM charset_flip ORDER BY id'
    await this.source.query(`CREATE USER '${user}'@'%' IDENTIFIED BY 'pintail';
      GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT ON *.* TO '${user}'@'%';
      CREATE DATABASE ${database};
      CREATE TABLE ${database}.charset_flip (id INT PRIMARY KEY, c TEXT CHARACTER SET latin1 NULL) DEFAULT CHARSET latin1;
      INSERT INTO ${database}.charset_flip VALUES (1, 'one')`)
    await this.register(database, 'cdc', user)
    await this.key(database)
    await this.check('the default case: mirrored', () => this.matches(database, table))
    // Past a pass of the stream, which records the table's default.
    await Bun.sleep(10_000)
    await this.end('term')
    this.step = 'a copy by the origin, its stream stopped'
    await this.source.query(`REVOKE REPLICATION SLAVE ON *.* FROM '${user}'@'%';
      ALTER TABLE ${database}.charset_flip DEFAULT CHARACTER SET utf8mb4`)
    await this.start(this.origin)
    await this.api(`/databases/${this.ids[database]}/tables/charset_flip/resync`, {})
    const deadline = Date.now() + 120_000
    for (;;) {
      const state = (await this.tables(database)).find((entry) => entry.name === 'charset_flip')?.state
      if (state === 'streaming' || Date.now() > deadline) break
      await Bun.sleep(500)
    }
    await this.end('term')
    await this.source.query(`GRANT REPLICATION SLAVE ON *.* TO '${user}'@'%';
      ALTER TABLE ${database}.charset_flip MODIFY c TEXT NULL;
      INSERT INTO ${database}.charset_flip VALUES (50, 'café');
      ALTER TABLE ${database}.charset_flip DEFAULT CHARACTER SET latin1;
      ALTER TABLE ${database}.charset_flip MODIFY c TEXT NULL`)
    this.step = 'forward after the origin\'s copy'
    await this.start(this.target)
    await this.check('a default changed under the origin\'s copy does not count past it', () => this.matches(database, table))
  }

  async verifyUpgraded(configuration: Record<string, unknown>, answers: string[][], localRows: string[], states: Record<string, string>, paused: string[], seen: Set<string>) {
    await this.check('settled queries answer as before', async () => {
      const now = await this.settled()
      return now.map((rows, at) => { const found = difference(answers[at]!, rows); return found && `query ${at + 1}: ${found}` }).find(Boolean)
    })
    await this.check('the local database answers as before', async () => difference(localRows, await this.localRows()))
    const now = await this.configuration()
    for (const [field, before] of Object.entries(configuration)) {
      await this.check(`${field} survive`, async () => Bun.deepEquals(before, now[field]) ? undefined : `${JSON.stringify(before)} became ${JSON.stringify(now[field])}`)
    }
    await this.check('stored source credentials still decrypt', async () => { await this.api(`/databases/${this.ids[this.main]}/test`, {}) })
    await this.everythingMatches('upgraded')
    await this.check('no table is recopied', async () => {
      const fresh = (await this.activity()).filter((run) => !seen.has(run.id))
      this.record('runs since the upgrade', JSON.stringify([...new Set(fresh.map((run) => `${run.kind}:${run.status}:${run.table ?? '*'}`))]), 'NOTE')
      const copies = fresh.filter((run) => /snapshot|resync/.test(run.kind))
      return copies.length ? copies.map((run) => `${run.kind} ${run.table} ${run.status} ${run.error ?? ''}`).join('; ') : undefined
    })
    await this.check('table states are kept', async () => {
      const tables = await this.tables(this.main)
      const moved = tables.filter((table) => states[table.name] !== table.state).map((table) => `${table.name}: ${states[table.name]} -> ${table.state} (${table.last_error})`)
      const still = tables.filter((table) => table.paused).map((table) => table.name)
      if (`${still}` !== `${paused}`) moved.push(`paused ${paused} -> ${still}`)
      return moved.join('; ')
    })
  }

  async newWork(label: string) {
    await this.source.query(memtableBurst(4))
    await this.source.query(`ALTER TABLE every_type ADD COLUMN extra VARCHAR(10) DEFAULT 'new'; UPDATE every_type SET extra = 'set' WHERE id < 5;
      ALTER TABLE altered DROP COLUMN born; CREATE TABLE born_after (id INT PRIMARY KEY, v VARCHAR(10)); INSERT INTO born_after VALUES (1, 'x');
      DELETE FROM ${this.polled}.stock WHERE id = 40`)
    await this.everythingMatches(`${label}, new DDL and DML`)
    await this.check(`${label}: a table created afterwards is mirrored`, () => this.matches(this.main, 'SELECT * FROM born_after ORDER BY id'))
    await this.check(`${label}: a paused table resumes`, async () => { await this.api(`/databases/${this.ids[this.main]}/tables/held_still/resume`, {}); return this.matches(this.main, 'SELECT * FROM held_still ORDER BY id') })
    // Releases before 0.1.8-rc4 stored these doubles in their own spelling;
    // the changelog says to resync. Rows written since are right.
    const doubles = 'SELECT * FROM wide_doubles ORDER BY id'
    const spelled = await this.matches(this.main, doubles, false, 5_000)
    if (spelled) {
      this.record(`${label}: wide JSON doubles keep the old spelling until a resync`, spelled, 'NOTE')
      await this.api(`/databases/${this.ids[this.main]}/tables/wide_doubles/resync`, {})
    }
    await this.check(`${label}: wide_doubles equals MySQL`, () => this.matches(this.main, doubles))
    // 0.1.7 added a NOT NULL column without recording what it reads in older
    // rows. The new release cannot know, so it has to say so.
    const unfilled = 'SELECT * FROM unfilled ORDER BY id'
    if (await this.matches(this.main, unfilled, false, 5_000)) {
      await this.check(`${label}: an unfilled NOT NULL column is named for a resync`, async () => {
        const output = await docker('logs', this.running!.container)
        return /resync_advised.*table=unfilled/.test(`${output.stdout}${output.stderr}`) ? undefined : 'unfilled answers wrong and nothing advises its resync'
      })
      await this.api(`/databases/${this.ids[this.main]}/tables/unfilled/resync`, {})
    }
    await this.check(`${label}: unfilled equals MySQL`, () => this.matches(this.main, unfilled))
    await this.check(`${label}: the quarantined table resyncs`, async () => { await this.api(`/databases/${this.ids[this.main]}/tables/keyless_held/resync`, {}); return this.matches(this.main, 'SELECT * FROM keyless_held', true) })
    await this.check(`${label}: the local database takes writes`, async () => { await this.wire(this.local, (connection) => connection.query("INSERT INTO notes VALUES (9001, 'after upgrade', 1, NULL)")) })
  }

  async waitForSegments() {
    const deadline = Date.now() + 120_000
    let last = ''
    let old = -1
    for (let round = 0; Date.now() < deadline; round += 1) {
      const { segment_upgrade: upgrade } = await this.api<{ segment_upgrade: { old_segments: number; current_format: number; tables: Array<{ table: string; formats: object }> } }>('/storage')
      last = `old_segments=${upgrade.old_segments} format=${upgrade.current_format} ${JSON.stringify(upgrade.tables.map((table) => [table.table, table.formats]))}`
      old = upgrade.old_segments
      if (old === 0) break
      await this.source.query(`UPDATE tags SET weight = ${round} WHERE scope = 'A'`)
      await Bun.sleep(1_000)
    }
    // Everything after this claims to read converted segments.
    this.record('every segment reaches the current format', last, old === 0 ? 'PASS' : 'FAIL')
  }

  /// The origin on a directory the new release wrote. Refusing is right;
  /// failing a table loudly is allowed; a wrong answer is not.
  async rollback(step: string) {
    await this.end('term')
    this.step = step
    try { await this.start(this.origin) } catch (error) {
      this.record('the older release refuses to start', text(error), /newer than this binary supports/.test(text(error)) ? 'NOTE' : 'FAIL')
      return
    }
    await this.source.query(`UPDATE tags SET weight = weight + 1; INSERT INTO journal VALUES ('2026-09-09 09:09:09', '${step}', 1);
      UPDATE readings SET note = 'rolled back' WHERE id < 30; UPDATE catalog SET price = price WHERE id = 1`)
    await Bun.sleep(20_000)
    const outcomes: Record<string, string[]> = { equal: [], refused: [], wrong: [] }
    for (const [database, set] of [[this.main, TABLES], [this.polled, POLLED]] as const) {
      for (const [name, { read, multiset }] of Object.entries(set)) {
        const found = await this.matches(database, read, multiset, 15_000)
        outcomes[!found ? 'equal' : found.startsWith('error:') ? 'refused' : 'wrong']!.push(found ? `${name} (${found.slice(0, 300).replace(/\/var\/lib\S+\//, '')})` : name)
      }
    }
    const local = await this.localRows().then((rows) => rows.some((row) => row.includes('after upgrade')) ? undefined : 'the row written after the upgrade is missing', (error) => `error: ${text(error)}`)
    outcomes[!local ? 'equal' : local.startsWith('error:') ? 'refused' : 'wrong']!.push(local ? `local notes (${local})` : 'local notes')
    this.record('tables answered right', outcomes.equal!.join(', ') || 'none', 'NOTE')
    this.record('tables refused with an error', outcomes.refused!.join('; ') || 'none', 'NOTE')
    const unhealthy = (await this.tables(this.main)).filter((table) => table.state === 'error').map((table) => table.name)
    this.record('tables in state error', unhealthy.join(', ') || 'none', 'NOTE')
    // A release that opens a newer directory instead of refusing it stops
    // change capture at the first table it cannot read, and goes on answering
    // the ones it can from where they stood. 0.1.7 shipped that way and
    // cannot be mended from here; it is excused only while its own API calls
    // every such table broken. No later release is excused.
    const frozen = outcomes.wrong!.every((entry) => unhealthy.includes(entry.split(' ')[0]!))
    const known = this.origin.startsWith('0.1.7') && frozen
    this.record('no table answers wrong', outcomes.wrong!.join('; ') || undefined, !outcomes.wrong!.length ? 'PASS' : known ? 'NOTE' : 'FAIL')
    await this.end('term')
  }

  async cleanup() {
    this.source?.destroy()
    if (KEEP) return
    await docker('network', 'disconnect', '--force', `${this.project}_default`, MYSQL_NAME).catch(() => undefined)
    await this.compose(this.target, 'down', '--volumes', '--remove-orphans').catch((error) => this.log(text(error)))
    await docker('volume', 'rm', this.copy).catch(() => undefined)
  }
}

/// Every setting 0.1.7 documented, away from its default, by file and by
/// environment. The startup lines say what a server took from them.
const OLD_FILE = `data_dir = "/var/lib/pintail"
global_spill_limit_bytes = 4294967296
[http]
bind = "0.0.0.0:8080"
[wire]
bind = "0.0.0.0:3306"
idle_timeout_seconds = 600
max_connections = 500
max_prepared_statements = 512
[query]
memory_limit_bytes = 134217728
spill_limit_bytes = 536870912
`
const OLD_ENVIRONMENT: Record<string, string> = {
  PINTAIL_BUILD_VERSION: 'kept', PINTAIL_DATA_DIR: '/var/lib/pintail', PINTAIL_SPILL_DIR: '/var/lib/pintail/spill',
  PINTAIL_QUERY_SPILL_LIMIT_BYTES: '536870912', PINTAIL_GLOBAL_SPILL_LIMIT_BYTES: '4294967296',
  PINTAIL_QUERY_MEMORY_LIMIT_BYTES: '268435456', PINTAIL_TOTAL_QUERY_MEMORY_LIMIT_BYTES: '1073741824',
  PINTAIL_MAX_CONCURRENT_QUERIES: '7', PINTAIL_QUERY_QUEUE_WAIT_SECONDS: '1.5', PINTAIL_RESERVED_QUERY_SLOTS: '1',
  PINTAIL_MAX_RESULT_ROWS: '100000', PINTAIL_LOG: 'debug', PINTAIL_ENVIRONMENT: 'kept', PINTAIL_RELEASE: 'kept',
  PINTAIL_SQL_MODE: 'NO_ENGINE_SUBSTITUTION', PINTAIL_META_BACKUP_HOURS: '3', PINTAIL_META_BACKUP_KEEP: '2',
  PINTAIL_COMPACTION_INPUT_ROWS: '40000', PINTAIL_COMPACTION_OUTPUT_ROWS: '100000', PINTAIL_MEMTABLE_KB: '2048',
  PINTAIL_PLAN_CACHE: 'off', PINTAIL_PLAN_CACHE_BYTES: '1048576', PINTAIL_PLAN_CACHE_ENTRIES: '16', PINTAIL_SCAN_THREADS: '3',
  PINTAIL_SECONDARY_INDEX: 'off', PINTAIL_SECONDARY_INDEX_CACHE_MB: '32', PINTAIL_SECONDARY_INDEX_COLUMNS: '2',
  PINTAIL_SIMD: 'scalar', PINTAIL_SMALL_READS: 'off', PINTAIL_INLINE_STATEMENTS: 'off', PINTAIL_DISABLE_SETTLED_MEMO: '1',
  PINTAIL_DISABLE_SHARED_QUERIES: '1', PINTAIL_DISABLE_ARGUMENT_PROJECTION: '1', PINTAIL_DISABLE_FUSED_FOLD: '1',
  PINTAIL_DISABLE_GROUPED_FOLD: '1', PINTAIL_DISABLE_PACKED_GROUP: '1',
}
async function settingsSurvive(origin: string, target: string) {
  const reported = async (version: string, how: 'file' | 'environment') => {
    const name = `pintail-upgrade-settings-${nonce}`
    const variables = how === 'environment' ? Object.entries(OLD_ENVIRONMENT).flatMap(([key, value]) => ['--env', `${key}=${value}`]) : []
    await docker('create', '--name', name, ...variables, `${IMAGE}:${version}`, ...(how === 'file' ? ['--config', '/etc/pintail.toml'] : []))
    try {
      const file = join(OUT, `${name}.toml`)
      writeFileSync(file, OLD_FILE)
      await docker('cp', file, `${name}:/etc/pintail.toml`)
      await docker('start', name)
      for (let attempt = 0; attempt < 60; attempt += 1) {
        const output = await docker('logs', name)
        const lines = `${output.stdout}\n${output.stderr}`
        if (lines.includes('wire listening')) {
          return Object.fromEntries([...lines.matchAll(/pintail (?:limits|paths):.*/g)].flatMap(([line]) =>
            [...line.matchAll(/(\w+)=(\[[^\]]*\]|"[^"]*"|\S+)/g)].map((found) => [found[1]!, found[2]!])))
        }
        await Bun.sleep(500)
      }
      throw new Error(`${version} did not start: ${(await docker('logs', '--tail', '5', name)).stderr}`)
    } finally { await docker('rm', '--force', '--volumes', name) }
  }
  for (const how of ['file', 'environment'] as const) {
    const entry: Check = { arm: origin, step: 'settings', check: `the old ${how} still configures the server`, status: 'PASS' }
    try {
      const before = await reported(origin, how)
      const after = await reported(target, how)
      // What a build reports about itself, not what it was told.
      const own = ['segment_format', 'non_default']
      const moved = Object.keys(before).filter((key) => !own.includes(key) && before[key] !== after[key]).map((key) => `${key}: ${before[key]} -> ${after[key]}`)
      if (Object.keys(before).length < 10) moved.push(`only ${Object.keys(before).length} settings reported`)
      if (moved.length) Object.assign(entry, { status: 'FAIL', detail: moved.join('; ') })
      checks.push({ ...entry, check: `settings reported by ${how}`, status: 'NOTE', detail: JSON.stringify(after) })
    } catch (error) { Object.assign(entry, { status: 'FAIL', detail: text(error) }) }
    checks.push(entry)
    console.log(`[upgrade] ${origin} settings: ${entry.status} ${entry.check} ${entry.detail ?? ''}`)
  }
}

async function main() {
  mkdirSync(OUT, { recursive: true })
  host = await dockerHost()
  let target = process.env.PINTAIL_UPGRADE_IMAGE
  const built = !target
  if (!target) {
    target = `upgrade-${nonce}`
    // The plain build: what is under test is the data directory, not speed.
    await command(['docker', 'build', '--build-arg', 'PINTAIL_PGO=0', '--tag', `${IMAGE}:${target}`, repository], { quiet: true })
  }
  await docker('run', '--detach', '--name', MYSQL_NAME, '--publish', '0:3306', '--tmpfs', '/var/lib/mysql:rw,size=3g',
    '--env', 'MYSQL_ROOT_PASSWORD=pintail-root', 'mysql:8.4', '--server-id=961', '--log-bin=mysql-bin', '--binlog-format=ROW',
    '--binlog-row-image=FULL', '--binlog-row-metadata=MINIMAL', '--gtid-mode=ON', '--enforce-gtid-consistency=ON',
    '--default-time-zone=+00:00', '--sql-mode=NO_ENGINE_SUBSTITUTION')
  const arms = ORIGINS.flatMap((origin) => STOPS.map((stop) => new Arm(origin, stop, target!)))
  try {
    mysqlPort = await publishedPort(MYSQL_NAME, 3306)
    for (let attempt = 0; ; attempt += 1) {
      try {
        const root = await mysql.createConnection({ host, port: mysqlPort, user: 'root', password: 'pintail-root', multipleStatements: true })
        await root.query("CREATE USER 'pintail'@'%' IDENTIFIED BY 'pintail'; GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT ON *.* TO 'pintail'@'%'")
        await root.end()
        break
      } catch (error) { if (attempt > 240) throw error; await Bun.sleep(500) }
    }
    for (const origin of ORIGINS) await settingsSurvive(origin, target)
    await Promise.all(arms.map((arm) => arm.run().catch((error) => arm.record('the arm runs to its end', `${text(error)}\n${error instanceof Error ? error.stack : ''}`))))
  } finally {
    await Promise.all(arms.map((arm) => arm.cleanup()))
    if (!KEEP) {
      await docker('rm', '--force', '--volumes', MYSQL_NAME).catch(() => undefined)
      if (built) await docker('image', 'rm', `${IMAGE}:${target}`).catch(() => undefined)
    }
  }
  const failed = checks.filter((check) => check.status === 'FAIL')
  const passed = checks.filter((check) => check.status === 'PASS').length
  writeFileSync(join(OUT, 'checks.json'), `${JSON.stringify(checks, null, 2)}\n`)
  console.log(`\n${failed.length ? 'FAIL' : 'PASS'}: ${passed} checks passed, ${failed.length} failed, ${Math.round((Date.now() - started) / 1000)} s`)
  for (const check of failed) console.log(`  FAIL ${check.arm} ${check.step}: ${check.check} - ${check.detail}`)
  process.exitCode = failed.length ? 1 : 0
}

await main()
