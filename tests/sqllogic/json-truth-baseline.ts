// Replays the JSON truth sweep on a Pintail release through the wire and
// lists the statements it answered as MySQL 8.4 does: the floor the oracle's
// sweep holds every later build to (support/oracle_json_truth_rc4.txt).
//
// 1. Run the sweep once on any build so it writes
//    validate-out/oracle-json-truth-statements.json.
// 2. Start a MySQL 8.4 with binary logging and the release's `pintail`
//    beside it, then:
//    bun tests/sqllogic/json-truth-baseline.ts <statements.json> <out.txt> [status.json]
//    with MYSQL_URL (mysql://user:pass@host:port) and PINTAIL_HTTP
//    (http://host:port) and PINTAIL_WIRE_PORT set.
import mysql from '../e2e/node_modules/mysql2/promise'
import { readFileSync, writeFileSync } from 'node:fs'

const [statementsPath, outPath, statusPath] = process.argv.slice(2)
if (!statementsPath || !outPath) throw new Error('usage: json-truth-baseline.ts <statements.json> <out.txt>')
const { fixture, statements } = JSON.parse(readFileSync(statementsPath, 'utf8')) as {
  fixture: string[]
  statements: Array<{ hash: string; family: string; sql: string }>
}
const source = new URL(process.env.MYSQL_URL ?? 'mysql://root:pw@127.0.0.1:13306')
const http = process.env.PINTAIL_HTTP ?? 'http://127.0.0.1:18120'
const wirePort = Number(process.env.PINTAIL_WIRE_PORT ?? 18121)

// Integers past 2^53 and JSON arrive as their text, so a release that is
// off by one there, or answers JSON where MySQL answers a number, does not
// pass by rounding or decoding.
const exact = {
  supportBigNumbers: true,
  bigNumberStrings: true,
  dateStrings: true,
  typeCast: (field: { type: string; string: () => string | null }, next: () => unknown) =>
    field.type === 'JSON' ? field.string() : next(),
}
const admin = await mysql.createConnection({
  host: source.hostname, port: Number(source.port), user: source.username, password: source.password,
  multipleStatements: true, ...exact,
})
await admin.query('DROP DATABASE IF EXISTS app; CREATE DATABASE app')
await admin.changeUser({ database: 'app' })
for (const sql of fixture) await admin.query(sql)

async function api(path: string, body?: unknown, token?: string) {
  const response = await fetch(http + path, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}) },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  const text = await response.text()
  if (!response.ok) throw new Error(`${path}: ${response.status} ${text}`)
  return text ? JSON.parse(text) : {}
}
const { token } = await api('/api/auth/setup', { email: 'baseline@pintail.local', password: 'baseline-password-1' })
const dsn = `mysql://${source.username}:${source.password}@${source.hostname}:${source.port}/app`
const database = await api('/api/databases', { name: 'app', dsn, mode: 'cdc' }, token)
await api(`/api/databases/${database.id}/probe`, undefined, token)
await api(`/api/databases/${database.id}/snapshot`, { force: false }, token)
for (;;) {
  const status = await api(`/api/databases/${database.id}/snapshot/status`, undefined, token)
  if (status.state === 'error') throw new Error(JSON.stringify(status))
  if (status.state === 'streaming' || status.state === 'polling') break
  await Bun.sleep(500)
}
const key = await api(`/api/databases/${database.id}/api-keys`, { name: 'baseline', scopes: ['query', 'read'] }, token)
const replica = await mysql.createConnection({ host: '127.0.0.1', port: wirePort, user: 'app', password: key.secret, database: 'app', ...exact })
for (const connection of [admin, replica]) await connection.query("SET SESSION sql_mode = ''")

// The kind of value a column type carries, as the oracle's sweep compares
// it (oracle_transport::type_class): widths do not count, kinds do.
const typeClass = (code: number) => {
  if ([1, 2, 3, 8, 9, 16].includes(code)) return 'integer'
  if (code === 13) return 'year'
  if (code === 0 || code === 246) return 'decimal'
  if (code === 4 || code === 5) return 'double'
  if (code === 245) return 'json'
  if (code === 10 || code === 14) return 'date'
  if ([7, 12, 17, 18].includes(code)) return 'datetime'
  if (code === 11 || code === 19) return 'time'
  if (code === 6) return 'null'
  if (code === 255) return 'geometry'
  return 'text'
}
const answer = async (connection: mysql.Connection, sql: string) => {
  try {
    const [rows, fields] = await connection.query({ sql, rowsAsArray: true })
    const shape = ((fields ?? []) as Array<{ name: string; columnType: number; flags: number }>)
      .map((field) => {
        const kind = typeClass(field.columnType)
        return [field.name, kind === 'integer' && (field.flags & 32) ? 'unsigned integer' : kind] as [string, string]
      })
    // Cells as text: a BIGINT 0 arrives as "0" and a TINYINT 0 as 0, and
    // the kind is compared through the shape instead.
    const text = (rows as unknown[][]).map((row) => row.map((cell) => (cell === null ? null : String(cell))))
    return { rows: JSON.stringify(text), shape }
  } catch (error) {
    return { error: (error as Error).message }
  }
}
const matched: string[] = []
// With the status file, each statement's own rows too, so a statement
// pinned as answered "as rc4 answers it" is pinned to rc4's rows.
const statuses: Array<{ hash: string; family: string; status: string; rows?: string; error?: string }> = []
const counts = { statements: 0, mysqlRefused: 0, matched: 0, differed: 0, refused: 0 }
for (const statement of statements) {
  counts.statements++
  const expected = await answer(admin, statement.sql)
  if (expected.error !== undefined) { counts.mysqlRefused++; continue }
  const actual = await answer(replica, statement.sql)
  const sameShape = (actual.shape ?? []).length === (expected.shape ?? []).length
    && (actual.shape ?? []).every(([name, kind], index) => {
      const [theirName, theirKind] = expected.shape![index]!
      return name === theirName && (kind === theirKind || kind === 'null' || theirKind === 'null')
    })
  const status = actual.rows === expected.rows && sameShape ? 'matched' : actual.error !== undefined ? 'refused' : 'differed'
  if (status === 'matched') { counts.matched++; matched.push(statement.hash) }
  else if (status === 'refused') counts.refused++
  else counts.differed++
  statuses.push({ hash: statement.hash, family: statement.family, status, rows: actual.rows, error: actual.error })
}
const release = process.env.RELEASE_LABEL ?? 'v0.1.8-rc4'
writeFileSync(outPath, [
  `# Statements of the JSON truth sweep that ${release} answered as MySQL 8.4 does,`,
  '# by the first 16 hex digits of the SHA-256 of their text.',
  '# Generated by tests/sqllogic/json-truth-baseline.ts; do not edit by hand.',
  ...[...new Set(matched)].sort(),
  '',
].join('\n'))
// An optional third path receives every statement's status, to compare
// two releases statement by statement.
if (statusPath) writeFileSync(statusPath, JSON.stringify(statuses))
console.log(JSON.stringify(counts))
await admin.end()
await replica.end()
