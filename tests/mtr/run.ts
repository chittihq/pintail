/// MySQL's own regression suite, replayed against Pintail.
///
/// `mysql-test/` in the MySQL server source is thirty years of what MySQL's
/// developers thought to check: every `func_*`, `group_by`, `subselect` and
/// `window_functions` file is a fixture followed by hundreds of SELECTs. Our
/// oracle can only generate what we thought to generate; this replays what
/// they did.
///
/// A read-only analytical replica has no business with most of the suite -
/// DDL, DML, transactions, locking, privileges, replication - so only the
/// query side is claimed. Each file's fixtures are built with CREATE TABLE and
/// INSERT into a per-file Pintail local database (the same query engine the
/// CDC replica runs, without waiting on replication for every statement) and
/// into a per-file MySQL schema, then every SELECT runs against both and the
/// answers are compared. Live MySQL is the oracle, not the `.result` files:
/// those pin one server version and carry EXPLAIN plans and warning text.
///
/// Tables the suite mutates in ways a local database cannot follow (UPDATE,
/// DELETE, ALTER, INSERT ... SELECT, views, temporaries) are marked tainted
/// from that statement on, and queries touching them are reported as skipped
/// rather than compared against a state we could not reproduce. Files
/// re-create tables under the same name constantly, so every CREATE gets a
/// fresh physical name (`t1__3`) and later references are rewritten to it;
/// DROP becomes a no-op on both sides, which keeps the two states identical.
///
/// The test files are GPLv2 and are fetched at run time from a pinned commit,
/// never vendored. Every statement is classified, every classification is
/// counted, and the report says how many SELECTs matched MySQL byte-for-byte -
/// the headline number - next to how many could not be compared and why.
///
/// The suite is a ratchet. Each exact statement has an identity (file, SQL
/// text, occurrence), `MTR_BANK=1` records the exact set in `baseline.json`,
/// and `MTR_GATE=1` fails the run when any banked statement stops being exact.
/// A file that loses statements is replayed once more before it counts, since
/// a client timeout under load is not a regression.
///
/// Run with: bun run run.ts
///           MTR_FILES=func_math,func_str bun run run.ts
///           MTR_FILES='^(func_|group_by|order_by)' bun run run.ts
///           MTR_SUITE=mariadb bun run run.ts
///           MTR_MODE=replica MTR_CASCADE=1 MTR_SUITE=mysql-innodb bun run run.ts
///           MTR_GATE=1 PINTAIL_MTR_BINARY=../../target/release/pintail bun run run.ts

import { createServer } from 'node:net'
import { createHash } from 'node:crypto'
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative, resolve } from 'node:path'
import { hasOuterOrderBy, SessionDrift, unorderedLimit } from './sql-reading.ts'
import mysql from 'mysql2/promise'
import { captureOracleState } from './oracle-state'

const repository = resolve(import.meta.dir, '..', '..')
const nonce = Date.now().toString(36)
const mysqlName = `pintail-mtr-mysql-${process.pid}-${nonce}`
const cacheDir = join(import.meta.dir, '.cache')
const runDir = join(repository, 'validate-out', 'mtr', 'runs', `${nonce}-${process.pid}`)
const diffsDir = join(runDir, 'diffs')
let provenance: { sourceCommit: string | null; sourceDirty: boolean | null; binarySha256: string } | undefined

/// Which regression suite to replay. The oracle is MySQL 8.4 for both: Pintail
/// answers as MySQL does, and MariaDB's suite contributes query shapes, not a
/// second set of semantics. Statements MySQL rejects count as mysql-error.
const SUITES = {
  mysql: { repo: 'mysql/mysql-server', ref: '99960bf74fa919347e4f4e3ca47672f333d6e91f', dir: ['mysql-test', 't'] },
  mariadb: { repo: 'MariaDB/server', ref: '170b1d70737be6f134448f51713cdc1ae215b420', dir: ['mysql-test', 'main'] },
  /// The storage engine's own suite, where the foreign-key action tests
  /// live. Not part of any gate: `MTR_CASCADE=1` replays it for the
  /// cascade measurement, at the same commit as the main suite.
  'mysql-innodb': { repo: 'mysql/mysql-server', ref: '99960bf74fa919347e4f4e3ca47672f333d6e91f', dir: ['mysql-test', 'suite', 'innodb', 't'] },
} as const
type SuiteName = keyof typeof SUITES
const SUITE_NAME = (process.env.MTR_SUITE ?? 'mysql') as SuiteName
if (!(SUITE_NAME in SUITES)) throw new Error(`MTR_SUITE must be one of ${Object.keys(SUITES).join(', ')}`)
const SUITE = SUITES[SUITE_NAME]
/// Commit to fetch the suite from. Pinned, so a banked baseline describes a
/// fixed set of statements; override only to measure a newer suite.
const REF = process.env.MTR_REF ?? SUITE.ref
const ORACLE_IMAGE = process.env.MTR_ORACLE_IMAGE ?? 'mysql:8.4'
/// Gate mode: fail when a statement the banked baseline records as exact is
/// no longer exact. Bank mode: write the baseline from this run.
const GATE = process.env.MTR_GATE === '1'
const BANK = process.env.MTR_BANK === '1'
/// `local` builds each file's fixtures in a Pintail local database. `replica`
/// runs every statement on a binlog-enabled MySQL and compares against a
/// Pintail database mirroring that schema through change capture, so
/// UPDATE, DELETE, ALTER, INSERT ... SELECT and DROP/CREATE cycles are
/// replayed instead of tainting their tables - and every file doubles as a
/// change-capture test.
const MODE = (process.env.MTR_MODE ?? 'local') as 'local' | 'replica'
if (MODE !== 'local' && MODE !== 'replica') throw new Error('MTR_MODE must be local or replica')
/// How long a query waits for the mirror to reach the source before it is
/// reported as replica-lag rather than compared.
const SYNC_TIMEOUT_MS = Number(process.env.MTR_SYNC_TIMEOUT_MS ?? '60000')
/// How long a sync waits for a quarantined table's automatic recopy.
const REPAIR_WAIT_MS = Number(process.env.MTR_REPAIR_WAIT_MS ?? '15000')
const DEBUG = process.env.MTR_DEBUG === '1'
/// With `MTR_LOCAL_DIR`: fail unless every compared statement is exact and
/// none stopped short of a comparison on the mirror's side. A directory of
/// reproductions has no baseline to ratchet against; each of its statements
/// is one the mirror once answered wrongly or could not answer.
const STRICT = process.env.MTR_STRICT === '1'
/// Cascade measurement (replica mode only, never a gate): replay just the
/// files that declare a foreign key with `ON DELETE/UPDATE CASCADE` or
/// `SET NULL`, whatever EXCLUDED_PATTERN says about their family, and
/// classify every compared SELECT that reads a table such a key acts on.
/// `MySQL` applies those actions inside the storage engine without row
/// events, so the mirror learns of them only from its cascade
/// reconciliation. The database runs with that reconciliation effectively
/// off; a SELECT that differs right after catch-up forces one pass and is
/// compared again:
///   exact      - equal right after catch-up;
///   stale      - different until the reconciliation pass, then equal;
///   wrong      - still different after the pass;
///   not-run    - the pass did not finish within its budget.
/// `MTR_FILES` narrows the scan; the ledger goes beside the run, never over
/// the tracked one.
const CASCADE = process.env.MTR_CASCADE === '1'
if (CASCADE && MODE !== 'replica') throw new Error('MTR_CASCADE=1 measures change capture; set MTR_MODE=replica')
if (CASCADE && (BANK || GATE)) throw new Error('MTR_CASCADE=1 is a measurement, not a gate; unset MTR_BANK and MTR_GATE')
/// A referential action MySQL performs without row events.
const INVISIBLE_FK_ACTION = /\bon\s+(delete|update)\s+(cascade|set\s+null)\b/i
/// The interval the cascade replay runs with between forced passes: long
/// enough never to fire on its own during a file.
const CASCADE_IDLE_INTERVAL_S = 1_000_000_000
/// How long a forced pass may take before the statement counts as not-run.
const CASCADE_PASS_BUDGET_MS = Number(process.env.MTR_CASCADE_PASS_MS ?? '20000')
type CascadeKind = 'exact' | 'stale' | 'wrong' | 'not-run'
const oracleSuffix = ORACLE_IMAGE === 'mysql:8.4' ? '' : `-${ORACLE_IMAGE.replace(/[^a-z0-9]+/gi, '')}`
const suffix = `${SUITE_NAME === 'mysql' ? '' : `-${SUITE_NAME}`}${MODE === 'replica' ? '-replica' : ''}${oracleSuffix}`
const baselinePath = join(import.meta.dir, `baseline${suffix}.json`)
/// Which main-suite files to run: a comma list of names, or a regex when it
/// starts with `^`. The default is every file EXCLUDED_PATTERN leaves.
const FILES = process.env.MTR_FILES ?? ''
/// `i/n`: this run replays every n-th file of the full selection, starting at
/// the i-th (1-based). The shards of one n partition the selection exactly,
/// so n runs together gate what one run does - replica mode waits on the
/// stream at every statement and is too slow for one CI job.
const SHARD = (() => {
  const text = process.env.MTR_SHARD
  if (!text) return undefined
  const match = /^(\d+)\/(\d+)$/.exec(text)
  const index = Number(match?.[1])
  const count = Number(match?.[2])
  if (!match || index < 1 || index > count) throw new Error(`MTR_SHARD must be i/n with 1 <= i <= n, got '${text}'`)
  return { index, count }
})()
/// Files whose subject a read-only analytical replica does not have, or which
/// drive the server itself (restarts, debug hooks, crashes, privileges). Every
/// other file in the suite runs: a file with nothing comparable costs a few
/// seconds and reports zero, and the counts say so.
const EXCLUDED_PATTERN =
  /(^|_|-)(innodb|myisam|heap|memory|merge|ndb|rpl|binlog|gtid|xa|lock|locking|flush|kill|restart|shutdown|crash|debug|dbug|sync|grant|privilege|role|acl|auth|password|ssl|plugin|audit|keyring|encrypt|partition|parts|fulltext|fts|gis|spatial|geometry|trigger|sp|event|events|handler|backup|clone|dd|upgrade|mysqldump|mysqlpump|mysqlbinlog|mysqladmin|mysqlcheck|mysqlshow|mysqlslap|mysqltest|bootstrap|init|log|slow|general|perfschema|performance|sys|thread|connect|connection|resource_group|temptable|undo|tablespace|compress|compression|archive|blackhole|csv|federated|sequence|wsrep|galera|spider|mroonga|rocksdb|s3|aria|maria|tokudb|query_cache|userstat|feedback|profiling|information_schema_db|secure|ps|mysql_client|client|server|startup|variables|sysvar|system|setup|signal|stack|file|dir|mdl|deadlock|bug\d+)(_|-|$)/
const LIMIT = Number(process.env.MTR_LIMIT ?? '0')
/// Fetch and classify only - no containers, no server. The fast check that
/// the tokenizer still understands the suite.
const PARSE_ONLY = process.env.MTR_PARSE_ONLY === '1'
/// How many files replay at once against the one oracle and the one server.
const JOBS = Math.max(1, Number(process.env.MTR_JOBS ?? '8'))
/// Statements that change what another session sees: a global default a new
/// session inherits, a plugin, an instance-wide lock, the accounts the
/// harness connects as. A file holding one is a barrier - the files before it
/// finish, it replays alone, then the files after it start - so every file
/// sees exactly the server state a one-at-a-time run in suite order gives it.
/// The banked baseline was recorded that way, globals leaked forward
/// included; running these files last instead moved ten banked answers.
/// A global sql_mode assignment, which Pintail cannot follow.
const GLOBAL_SQL_MODE = /^\s*set\s+(?:global\s+|@@global\.)sql_mode\b/i
/// A session returning to the server's sql_mode.
const SESSION_SQL_MODE_DEFAULT = /^\s*set\s+(?:session\s+|local\s+|@@session\.|@@local\.|@@)?sql_mode\s*=\s*default\s*;?\s*$/i

const SERVER_WIDE =
  /^\s*(set\s+(global|persist|persist_only)\b|set\s+@@(global|persist|persist_only)\.|install\b|uninstall\b|flush\s+tables\s+with\s+read\s+lock\b|lock\s+instance\b|grant\b|revoke\b|(create|drop|rename|alter)\s+user\b|set\s+password\b|flush\s+privileges\b|(insert|replace|update|delete)\s+(ignore\s+)?(into\s+|from\s+)?`?mysql`?\.)/i
/// Per-statement client-side timeout on both sides.
const QUERY_TIMEOUT_MS = Number(process.env.MTR_QUERY_TIMEOUT_MS ?? '30000')

type Kind =
  | 'exact'
  | 'mismatch'
  | 'name-mismatch'
  | 'pintail-error'
  | 'mysql-error'
  | 'tainted'
  | 'setup'
  | 'setup-rejected'
  | 'unsupported-setup'
  | 'session'
  /// A SELECT both sides answered, differently, after one side refused a
  /// session statement the other accepted: the two sessions differ, so the
  /// difference says nothing about the SELECT. The refusal itself is an
  /// error class, and a SELECT Pintail could not run stays a Pintail error.
  | 'session-diverged'
  | 'skipped'
  | 'volatile'
  /// Replica mode: the mirror did not reach the source in time.
  | 'replica-lag'
  /// Replica mode: a table the query reads was still being rebuilt or had
  /// failed, so the mirror has no settled answer to compare.
  | 'replica-unsettled'

interface FileResult {
  file: string
  statements: number
  counts: Record<Kind, number>
  parserNote?: string
  errorClasses: Record<string, number>
  /// Identities of the statements that matched exactly, sorted.
  exact: string[]
  /// Identities of the statements the oracle refused for their size
  /// (ER_TOO_BIG_SELECT). The refusal compares the oracle's own row estimate
  /// against the session's MAX_JOIN_SIZE, the estimate moves with table
  /// statistics the oracle refreshes in the background, and a statement it
  /// refuses has no answer to compare in this run.
  oracleRefused: string[]
  /// `MTR_CASCADE=1`: compared SELECTs reading a cascade-affected table.
  cascade?: Record<CascadeKind, number>
}

interface Stmt {
  sql: string
  sorted: boolean
  masked: boolean
  expectError: boolean
  line: number
}

let mysqlRoot: mysql.Connection | undefined
let mysqlStarted = false
let mysqlHost = ''
let mysqlPort = 0
let pintailProcess: ReturnType<typeof Bun.spawn> | undefined
let pintailDataDir = ''
let pintailHttpPort = 0
let pintailWirePort = 0
let pintailUrl = ''
let token = ''

// Comparison uses complete rows; only the diagnostic sample is bounded.
function diffSample(rows: string[]): string {
  return rows.map((row) => row.length > 4096
    ? `${row.slice(0, 4096)}… [${row.length} characters total]`
    : row).join(' ‖ ')
}

function log(message: string) {
  // The gate replays both suites at once into one log; the tag says whose line it is.
  console.log(`[mtr${SUITE_NAME === 'mysql' ? '' : `:${SUITE_NAME}`}] ${message}`)
}

async function command(args: string[], options: { cwd?: string; quiet?: boolean } = {}) {
  const child = Bun.spawn(args, {
    cwd: options.cwd ?? repository,
    stdout: options.quiet ? 'pipe' : 'inherit',
    stderr: options.quiet ? 'pipe' : 'inherit',
  })
  const stdout = options.quiet ? await new Response(child.stdout).text() : ''
  const stderr = options.quiet ? await new Response(child.stderr).text() : ''
  const status = await child.exited
  if (status !== 0) throw new Error(`${args.join(' ')} failed (${status}): ${stderr}`)
  return { stdout: stdout.trim(), stderr: stderr.trim() }
}

async function docker(...args: string[]) {
  return command(['docker', ...args], { quiet: true })
}

async function dockerHost(): Promise<string> {
  let endpoint = process.env.DOCKER_HOST?.trim()
  if (!endpoint) {
    const context = (await docker('context', 'show')).stdout
    endpoint = (await docker('context', 'inspect', context, '--format', '{{.Endpoints.docker.Host}}')).stdout
  }
  if (!endpoint.startsWith('ssh://')) return '127.0.0.1'
  // URL parsing keeps an IPv6 literal (ssh://user@[fd7a::1]) intact.
  const target = new URL(endpoint).hostname.replace(/^\[|\]$/g, '')
  const ssh = await command(['ssh', '-G', target], { quiet: true })
  const hostname = ssh.stdout.split('\n').find((line) => line.startsWith('hostname '))?.slice('hostname '.length)
  if (!hostname) throw new Error(`could not resolve Docker SSH target ${target}`)
  return hostname
}

async function publishedPort(name: string, containerPort: number): Promise<number> {
  const output = (await docker('port', name, `${containerPort}/tcp`)).stdout
  const match = output.split('\n')[0]?.match(/:(\d+)$/)
  if (!match) throw new Error(`Docker did not publish ${name}:${containerPort}`)
  return Number(match[1])
}

async function freePort(): Promise<number> {
  return new Promise((resolvePort, reject) => {
    const server = createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      if (!address || typeof address === 'string') {
        server.close()
        reject(new Error('could not allocate a local port'))
        return
      }
      server.close((error) => (error ? reject(error) : resolvePort(address.port)))
    })
  })
}

/// Every value as the text the server sent, so the comparison is the one the
/// oracle makes: byte-for-byte, no client-side number or date parsing.
const textConnection = (options: mysql.ConnectionOptions) =>
  mysql.createConnection({
    ...options,
    typeCast: (field) => field.string(),
    supportBigNumbers: true,
    bigNumberStrings: true,
    dateStrings: true,
  })

async function api<T>(path: string, options: { method?: string; body?: unknown; auth?: boolean } = {}): Promise<T> {
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  if (options.auth !== false && token) headers.authorization = `Bearer ${token}`
  const response = await fetch(`${pintailUrl}${path}`, {
    method: options.method ?? 'GET',
    headers,
    body: options.body === undefined ? undefined : JSON.stringify(options.body),
  })
  const text = await response.text()
  if (!response.ok) throw new Error(`${options.method ?? 'GET'} ${path} → ${response.status}: ${text}`)
  return text ? (JSON.parse(text) as T) : (undefined as T)
}

// ---------------------------------------------------------------------------
// Fetching the suite

async function fetchText(url: string): Promise<string> {
  const response = await fetch(url, { headers: { 'user-agent': 'pintail-mtr' } })
  if (!response.ok) throw new Error(`${url} → ${response.status}`)
  return response.text()
}

type TreeEntry = { path: string; type: string; sha: string }

/// Walks the tree one directory at a time: a recursive listing of a whole
/// server repository is truncated by the API.
/// A directory of `.test` files to replay instead of an upstream suite: the
/// reproduction loop for a finding, with invented schemas.
const LOCAL_DIR = process.env.MTR_LOCAL_DIR ? resolve(process.env.MTR_LOCAL_DIR) : undefined
if (STRICT && !LOCAL_DIR) throw new Error('MTR_STRICT=1 judges a directory of reproductions; set MTR_LOCAL_DIR')
/// Where the ledger of a run goes. The tracked one describes the pinned
/// suite; a directory of reproductions writes beside its own run instead.
const ledgerDir = LOCAL_DIR || CASCADE ? join(runDir, 'ledger') : import.meta.dir
/// The oracle's "the SELECT would examine more than MAX_JOIN_SIZE rows".
const ER_TOO_BIG_SELECT = 1104

async function listTestFiles(): Promise<string[]> {
  if (LOCAL_DIR) {
    return readdirSync(LOCAL_DIR).filter((name) => name.endsWith('.test')).map((name) => name.slice(0, -'.test'.length)).sort()
  }
  // The engine suite shares the main suite's commit, so its listing needs a
  // name of its own in that commit's cache.
  const cached = join(cacheDir, REF, `_index${SUITE.dir.slice(2).map((part) => `-${part}`).join('')}.json`)
  if (existsSync(cached)) return JSON.parse(readFileSync(cached, 'utf8')) as string[]
  let sha = REF
  for (const part of SUITE.dir) {
    const tree = JSON.parse(await fetchText(`https://api.github.com/repos/${SUITE.repo}/git/trees/${sha}`)) as { tree: TreeEntry[] }
    const entry = tree.tree.find((e) => e.path === part && e.type === 'tree')
    if (!entry) throw new Error(`${SUITE.dir.join('/')} not found in ${SUITE.repo} at ${REF}`)
    sha = entry.sha
  }
  const tree = JSON.parse(await fetchText(`https://api.github.com/repos/${SUITE.repo}/git/trees/${sha}`)) as { tree: TreeEntry[]; truncated: boolean }
  if (tree.truncated) throw new Error(`the ${SUITE.dir.join('/')} listing was truncated`)
  const files = tree.tree
    .filter((entry) => entry.type === 'blob' && entry.path.endsWith('.test'))
    .map((entry) => entry.path.slice(0, -'.test'.length))
    .sort()
  if (files.length === 0) throw new Error(`no test files found under ${SUITE.dir.join('/')} at ${REF}`)
  mkdirSync(join(cacheDir, REF), { recursive: true })
  writeFileSync(cached, JSON.stringify(files))
  return files
}

async function fetchCached(relative: string): Promise<string> {
  if (LOCAL_DIR) return readFileSync(join(LOCAL_DIR, relative.split('/').pop()!), 'utf8')
  const path = join(cacheDir, REF, relative.replace(/\//g, '__'))
  if (existsSync(path)) return readFileSync(path, 'utf8')
  const text = await fetchText(`https://raw.githubusercontent.com/${SUITE.repo}/${REF}/${relative}`)
  mkdirSync(join(cacheDir, REF), { recursive: true })
  writeFileSync(path, text)
  return text
}

/// Include files that check the environment, wait on the server or restart
/// it. Their statements are not the test's subject, and several would
/// disturb a shared server.
const SKIPPED_INCLUDES =
  /^(have_|not_|no_|is_|wait|count_sessions|check|restart|start_mysqld|shutdown|kill|mtr_|big_test|elide|force_|assert|save_|restore_|rpl\/|master-slave|mysqlbinlog|search_pattern|implicit_commit|execute_with_statistics|store_histogram|mem_cnt|expect_qep|check_qep|explain|read_only|turn_off_only_full_group_by|restore_sql_mode|linux|windows|default_|begin_include|end_include|show_|filter_|galera|wsrep|innodb|myisam|partition|debug|dbug|sync|ps_|protocol|valgrind|asan|tsan|ubsan)/

/// Inlines `source include/x.inc` so a test that defines its queries in a
/// shared include is replayed rather than counted as empty. Paths resolve
/// against the suite's mysql-test root; recursion stops at four levels.
async function expandSources(text: string, depth = 0): Promise<string> {
  if (depth > 4) return text
  const out: string[] = []
  for (const line of text.split('\n')) {
    const match = line.trim().match(/^(?:--)?\s*source\s+([\w./$-]+?)\s*;?\s*$/i)
    const target = match?.[1]
    if (!target || target.includes('$')) {
      out.push(line)
      continue
    }
    const relative = target.replace(/^(\.\.\/)+/, '')
    const name = relative.replace(/^include\//, '')
    if (!relative.startsWith('include/') || SKIPPED_INCLUDES.test(name)) {
      out.push('')
      continue
    }
    // Not swallowed. A lost include drops its statements, and a statement's
    // identity is its text plus which occurrence it is - so the NEXT
    // identical statement inherits the missing one's id and is banked under
    // it. A file that cannot be assembled is not a file that passed.
    out.push(await expandSources(await fetchCached(`${SUITE.dir[0]}/${relative}`), depth + 1))
  }
  return out.join('\n')
}

async function fetchTestFile(name: string): Promise<string> {
  return expandSources(await fetchCached(`${SUITE.dir.join('/')}/${name}.test`))
}

/// Functions whose answer depends on the moment, the session or the server
/// rather than on the data, so two engines legitimately differ.
const VOLATILE = /\b(rand|uuid|uuid_short|now|sysdate|curdate|curtime|current_date|current_time|current_timestamp|localtime|localtimestamp|utc_date|utc_time|utc_timestamp|unix_timestamp\s*\(\s*\)|connection_id|last_insert_id|found_rows|row_count|benchmark|sleep|get_lock|release_lock|is_free_lock|is_used_lock|version|database|schema|user|current_user|session_user|system_user|current_role|master_pos_wait|source_pos_wait|ps_current_thread_id|statement_digest|icu_version)\s*\(|@@|\binformation_schema\b|\bperformance_schema\b|\bmysql\.\w/i

function statementId(file: string, sql: string, seen: Map<string, number>): string {
  const normalized = sql.replace(/\s+/g, ' ').trim()
  const occurrence = (seen.get(normalized) ?? 0) + 1
  seen.set(normalized, occurrence)
  return new Bun.CryptoHasher('sha1').update(`${file}\n${normalized}\n${occurrence}`).digest('hex').slice(0, 16)
}

// ---------------------------------------------------------------------------
// Parsing the mysqltest language, just enough

/// Commands that take the rest of the line (through the delimiter) as their
/// argument, so the statement that follows must not be read as SQL.
const STATEMENT_COMMANDS = new Set([
  'eval', 'query', 'query_vertical', 'query_horizontal', 'send', 'send_eval', 'let', 'echo', 'exec',
  'exec_in_background', 'system', 'error', 'die', 'skip', 'source', 'connect', 'connection',
  'disconnect', 'sleep', 'real_sleep', 'reap', 'remove_file', 'remove_files_wildcard', 'cat_file',
  'copy_file', 'move_file', 'chmod', 'mkdir', 'rmdir', 'list_files', 'file_exists', 'change_user',
  'character_set', 'replace_column', 'replace_result', 'replace_regex', 'replace_numeric_round',
  'sorted_result', 'partially_sorted_result', 'lowercase_result', 'disable_warnings', 'enable_warnings',
  'disable_query_log', 'enable_query_log', 'disable_result_log', 'enable_result_log', 'disable_info',
  'enable_info', 'disable_metadata', 'enable_metadata', 'disable_ps_protocol', 'enable_ps_protocol',
  'disable_abort_on_error', 'enable_abort_on_error', 'disable_reconnect', 'enable_reconnect',
  'disable_testcase', 'enable_testcase', 'disable_connect_log', 'enable_connect_log', 'disable_async_client',
  'enable_async_client', 'disable_ps2_protocol', 'enable_ps2_protocol', 'disable_session_track_info',
  'enable_session_track_info', 'horizontal_results', 'vertical_results', 'start_timer', 'end_timer',
  'inc', 'dec', 'sync_with_master', 'sync_slave_with_master', 'save_master_pos', 'wait_for_slave_to_stop',
  'require', 'result_format', 'force-rmdir', 'force-cpdir', 'output', 'expr', 'assert', 'reset_connection',
  'exit', 'shutdown_server', 'wait_for_pop_to_finish',
])
/// Commands whose body runs until a terminator line.
const BLOCK_COMMANDS = new Set(['perl', 'write_file', 'append_file'])

function parse(text: string): { statements: Stmt[]; note?: string } {
  const lines = text.split('\n')
  const statements: Stmt[] = []
  let delimiter = ';'
  let buffer: string[] = []
  let bufferStart = 0
  let sorted = false
  let masked = false
  let expectError = false
  let braceDepth = 0
  let note: string | undefined
  let blockTerminator: string | undefined

  const flush = (line: number) => {
    const sql = buffer.join('\n').trim()
    buffer = []
    if (!sql) return
    statements.push({ sql, sorted, masked, expectError, line })
    sorted = false
    masked = false
    expectError = false
  }

  for (let index = 0; index < lines.length; index += 1) {
    const raw = lines[index]!
    const line = raw.trim()
    if (blockTerminator !== undefined) {
      if (line === blockTerminator) blockTerminator = undefined
      continue
    }
    if (braceDepth > 0) {
      // Inside a while/if block: control flow we do not run.
      braceDepth += (line.match(/{/g) ?? []).length
      braceDepth -= (line.match(/}/g) ?? []).length
      continue
    }
    if (buffer.length === 0) {
      if (line === '' || line.startsWith('#')) continue
      const command = line.startsWith('--') ? line.slice(2).trim() : line
      const word = command.split(/[\s(]/)[0]?.toLowerCase() ?? ''
      if (word === 'delimiter') {
        const next = command.slice('delimiter'.length).trim()
        delimiter = next.endsWith(delimiter) && next.length > delimiter.length ? next.slice(0, -delimiter.length).trim() : next
        if (delimiter === '') delimiter = ';'
        continue
      }
      if (BLOCK_COMMANDS.has(word)) {
        blockTerminator = command.match(/<<\s*(\w+)/)?.[1] ?? 'EOF'
        continue
      }
      if (word === 'while' || word === 'if') {
        braceDepth = (line.match(/{/g) ?? []).length - (line.match(/}/g) ?? []).length
        if (braceDepth <= 0) braceDepth = 1
        continue
      }
      if (line === '}' || line === '{') continue
      if (line.startsWith('--') || STATEMENT_COMMANDS.has(word)) {
        if (word === 'error') expectError = true
        if (word === 'sorted_result' || word === 'partially_sorted_result') sorted = true
        if (word.startsWith('replace_') || word === 'lowercase_result') masked = true
        if (word === 'query' || word === 'query_vertical' || word === 'query_horizontal') {
          // `--query SELECT ...` is a statement in disguise; keep the SQL.
          buffer.push(command.slice(word.length))
          bufferStart = index + 1
          if (command.trimEnd().endsWith(delimiter)) {
            buffer[buffer.length - 1] = buffer[buffer.length - 1]!.trimEnd().slice(0, -delimiter.length)
            flush(bufferStart)
          }
          continue
        }
        // Multi-line commands (eval/let/echo) run to the delimiter.
        if (STATEMENT_COMMANDS.has(word) && !command.trimEnd().endsWith(delimiter) && !line.startsWith('--')) {
          let cursor = index + 1
          while (cursor < lines.length && !lines[cursor]!.trimEnd().endsWith(delimiter)) cursor += 1
          index = cursor
        }
        if (word === 'eval' || word === 'let' || word === 'echo' || word === 'exec' || word === 'system') {
          // They consumed the statement; whatever flags were set apply to nothing.
          sorted = false
          masked = false
          expectError = false
        }
        continue
      }
      bufferStart = index + 1
    }
    const content = raw.replace(/\s+$/, '')
    if (content.endsWith(delimiter)) {
      buffer.push(content.slice(0, -delimiter.length))
      flush(bufferStart)
    } else {
      buffer.push(content)
    }
  }
  if (buffer.length) note = `${buffer.length} trailing lines without a delimiter were dropped`
  return { statements, note }
}

// ---------------------------------------------------------------------------
// Classification and rewriting

const IDENT = String.raw`\x60?([A-Za-z_][A-Za-z0-9_]*)\x60?`

function firstWords(sql: string): string {
  return sql.replace(/^\s*\/\*.*?\*\/\s*/s, '').toLowerCase().replace(/\s+/g, ' ').slice(0, 40)
}

/// How a session variable can be spelled before its name. `SET x`,
/// `SET SESSION x`, `SET LOCAL x`, `SET @@x`, `SET @@SESSION.x` and
/// `SET @@LOCAL.x` all set the same thing, and a check that knew only the
/// first two let the rest through.
const SESSION_SCOPE = String.raw`(?:session\s+|local\s+|@@session\.|@@local\.|@@)?`

/// Opens a transaction: what turns autocommit off, however it is spelled.
const AUTOCOMMIT_OFF = new RegExp(String.raw`^set\s+${SESSION_SCOPE}autocommit\s*=\s*(?:0|off|false)\b`, 'i')
/// Closes one.
const AUTOCOMMIT_ON = new RegExp(String.raw`^set\s+${SESSION_SCOPE}autocommit\s*=\s*(?:1|on|true)\b`, 'i')

function createdTable(sql: string): string | undefined {
  return new RegExp(String.raw`^\s*create\s+(?:temporary\s+)?table\s+(?:if\s+not\s+exists\s+)?(?:\w+\.)?${IDENT}`, 'i').exec(sql)?.[1]
}

/// Tables a statement changes in a way a local database cannot follow.
function mutatedTables(sql: string): string[] {
  const found: string[] = []
  const patterns = [
    String.raw`^\s*update\s+(?:low_priority\s+)?(?:ignore\s+)?${IDENT}`,
    String.raw`^\s*delete\s+(?:low_priority\s+)?(?:quick\s+)?(?:ignore\s+)?from\s+${IDENT}`,
    String.raw`^\s*delete\s+${IDENT}\s+from`,
    String.raw`^\s*alter\s+(?:ignore\s+)?table\s+${IDENT}`,
    String.raw`^\s*truncate\s+(?:table\s+)?${IDENT}`,
    String.raw`^\s*replace\s+(?:into\s+)?${IDENT}`,
    String.raw`^\s*insert\s+(?:\w+\s+)*?(?:into\s+)?${IDENT}`,
    String.raw`^\s*load\s+data\s+.*?\s+into\s+table\s+${IDENT}`,
    String.raw`^\s*rename\s+table\s+${IDENT}`,
    String.raw`^\s*create\s+(?:or\s+replace\s+)?(?:algorithm\s*=\s*\w+\s+)?(?:definer\s*=\s*\S+\s+)?(?:sql\s+security\s+\w+\s+)?view\s+${IDENT}`,
    String.raw`^\s*create\s+(?:temporary\s+)?table\s+(?:if\s+not\s+exists\s+)?${IDENT}`,
    String.raw`^\s*(?:create|drop)\s+(?:unique\s+|fulltext\s+|spatial\s+)?index\s+\w+\s+on\s+${IDENT}`,
  ]
  for (const pattern of patterns) {
    const match = new RegExp(pattern, 'is').exec(sql)
    if (match?.[1]) found.push(match[1].toLowerCase())
  }
  return found
}

function isQuery(sql: string): boolean {
  return /^\s*(?:\/\*.*?\*\/\s*)?(?:select|with|\(\s*select|values|table)\b/is.test(sql) && !/\binto\s+(?:outfile|dumpfile|@)/i.test(sql)
}

function isSimpleInsert(sql: string): boolean {
  return /^\s*insert\s+(?:ignore\s+)?(?:into\s+)?[\w`.]+\s*(?:\([^)]*\)\s*)?values?\s*\(/is.test(sql) && !/\bon\s+duplicate\b|^\s*insert\s+ignore/i.test(sql)
}

function isSimpleCreate(sql: string): boolean {
  if (!/^\s*create\s+table\s+(?:if\s+not\s+exists\s+)?[\w`.]+\s*\(/is.test(sql)) return false
  if (/\)\s*(?:as\s+)?select\b|\blike\s+[\w`]/i.test(sql)) return false
  return true
}

function isSession(sql: string): boolean {
  return /^\s*(?:set\s+(?!global\b|persist\b|@@global\.|@@persist|password)|use\s+\w+|get\s+(?:current\s+)?diagnostics\b)/i.test(sql)
}

class Epochs {
  private epochs = new Map<string, number>()
  private tainted = new Set<string>()

  create(name: string, supported: boolean) {
    const key = name.toLowerCase()
    this.epochs.set(key, (this.epochs.get(key) ?? 0) + 1)
    if (supported) this.tainted.delete(key)
    else this.tainted.add(key)
  }

  taint(name: string) {
    const key = name.toLowerCase()
    if (!this.epochs.has(key)) this.epochs.set(key, 1)
    this.tainted.add(key)
  }

  physical(name: string): string {
    const key = name.toLowerCase()
    const epoch = this.epochs.get(key)
    return epoch === undefined ? name : `${name}__${epoch}`
  }

  /// Rewrites every tracked table name to its current physical name.
  rewrite(sql: string): string {
    let out = sql
    for (const [key, epoch] of this.epochs) {
      out = out.replace(new RegExp(String.raw`(?<![\w$.])\x60?(${key})\x60?(?![\w$])`, 'gi'), (whole, matched: string) =>
        whole.startsWith('`') ? `\`${matched}__${epoch}\`` : `${matched}__${epoch}`,
      )
    }
    return out
  }

  touchesTainted(sql: string): string | undefined {
    for (const key of this.tainted) {
      if (new RegExp(String.raw`(?<![\w$.])\x60?${key}\x60?(?![\w$])`, 'i').test(sql)) return key
    }
    return undefined
  }
}

// ---------------------------------------------------------------------------
// Comparing

interface Answer {
  names: string[]
  rows: string[][]
}

function canonicalRows(rows: string[][], ordered: boolean): string[] {
  const lines = rows.map((row) => row.map((value) => (value === null ? 'NULL' : String(value))).join('\t'))
  return ordered ? lines : lines.sort()
}

function errorClass(message: string): string {
  if (/PROTOCOL_SEQUENCE_TIMEOUT/.test(message)) return `timed out after ${QUERY_TIMEOUT_MS / 1000}s`
  const cleaned = message.replace(/`[^`]*`|'[^']*'|"[^"]*"|\b\d+\b/g, '_').replace(/\s+/g, ' ').trim()
  return cleaned.slice(0, 90)
}

/// One side of the comparison. mysql2 destroys a connection whose query hit
/// the client timeout, so the next statement would fail with "closed state"
/// instead of running; a dead connection is reopened before the next use.
/// Session state set through SET is lost with it, which the counts show as
/// ordinary mismatches rather than hiding.
///
/// Every statement carries the client timeout, fixtures included: a suite
/// written for another optimizer can hold the oracle in planning for hours.
/// A timeout only abandons the client side, so a side given `kill` also
/// stops the statement on its server.
class Side {
  private connection: mysql.Connection | undefined
  constructor(
    private readonly open: () => Promise<mysql.Connection>,
    private readonly kill?: (threadId: number) => Promise<unknown>,
  ) {}

  async query<T extends mysql.QueryResult = mysql.RowDataPacket[][]>(
    options: string | mysql.QueryOptions,
  ): Promise<[T, mysql.FieldPacket[]]> {
    const connection = this.connection ?? (this.connection = await this.open())
    const request = typeof options === 'string' ? { sql: options } : options
    try {
      return await connection.query<T>({ timeout: QUERY_TIMEOUT_MS, ...request })
    } catch (error) {
      if (isDead(error)) {
        const threadId = connection.threadId
        connection.destroy()
        this.connection = undefined
        if (this.kill && threadId) await this.kill(threadId).catch(() => {})
      }
      throw error
    }
  }

  async end() {
    await this.connection?.end().catch(() => {})
    this.connection = undefined
  }
}

function isDead(error: unknown): boolean {
  const code = (error as { code?: string }).code ?? ''
  return (
    /PROTOCOL_CONNECTION_LOST|PROTOCOL_SEQUENCE_TIMEOUT|ECONNRESET|EPIPE|PROTOCOL_ENQUEUE_AFTER_FATAL_ERROR/.test(code) ||
    /closed state/.test(String(error))
  )
}

async function runFile(name: string, text: string, root: mysql.Connection, host: string): Promise<FileResult> {
  const counts: Record<Kind, number> = {
    exact: 0, mismatch: 0, 'name-mismatch': 0, 'pintail-error': 0, 'mysql-error': 0, tainted: 0,
    setup: 0, 'setup-rejected': 0, 'unsupported-setup': 0, session: 0, skipped: 0, volatile: 0,
    'replica-lag': 0, 'replica-unsettled': 0, 'session-diverged': 0,
  }
  const exactIds: string[] = []
  const refusedIds: string[] = []
  const seen = new Map<string, number>()
  const errorClasses: Record<string, number> = {}
  const { statements, note } = parse(text)
  const schema = `mtr_${name.replace(/[^a-z0-9]/gi, '_').toLowerCase()}`.slice(0, 48)
  const diffLines: string[] = []
  const errorLines: string[] = []

  await root.query(`DROP DATABASE IF EXISTS ${schema}`)
  await root.query(`CREATE DATABASE ${schema}`)
  const local = await api<{ id: string }>('/api/databases/local', { method: 'POST', body: { name: schema } })
  const key = await api<{ secret: string }>(`/api/databases/${local.id}/api-keys`, {
    method: 'POST',
    body: { name: 'mtr', scopes: ['query', 'read'] },
  })
  const my = new Side(
    () => textConnection({ host, port: mysqlPort, user: 'root', password: 'pintail-root', database: schema, multipleStatements: false }),
    (threadId) => root.query(`KILL ${threadId}`),
  )
  const pt = new Side(() =>
    textConnection({ host: '127.0.0.1', port: pintailWirePort, user: schema, password: key.secret, database: schema }),
  )
  const epochs = new Epochs()
  const drift = new SessionDrift()
  let inTransaction = false
  // MySQL's global sql_mode once this file changed it (see GLOBAL_SQL_MODE).
  let globalSqlMode: string | undefined

  const run = async (connection: Side, sql: string): Promise<Answer> => {
    const [rows, fields] = await connection.query<mysql.RowDataPacket[][]>({ sql, rowsAsArray: true, timeout: QUERY_TIMEOUT_MS })
    return { names: (fields ?? []).map((field) => field.name), rows: rows as unknown as string[][] }
  }

  try {
    for (const statement of statements) {
      const sql = statement.sql
      // A local database has no transactions: a row written inside one stays
      // written when MySQL rolls it back, so its table stops being comparable.
      const head = firstWords(sql)
      if (/^(begin|start transaction|xa start)/.test(head) || AUTOCOMMIT_OFF.test(head)) inTransaction = true
      if ((/^(commit|rollback)\b/.test(head) && !/^rollback to/.test(head)) || AUTOCOMMIT_ON.test(head)) inTransaction = false
      if (statement.expectError) {
        counts.skipped += 1
        continue
      }
      if (isSession(sql)) {
        counts.session += 1
        // Through the same rewriting every other statement gets. Forwarded
        // as written, `SET @x = (SELECT ... FROM t1)` names a table that
        // exists here only as `t1__N`, so it failed on both sides - and
        // every later query reading @x then compared two NULLs and banked
        // the agreement as an exact match.
        const session = epochs.rewrite(sql)
        const mysqlRan = await my.query(session).then(() => true, () => false)
        const pintailRan = await pt
          .query(globalSqlMode !== undefined && SESSION_SQL_MODE_DEFAULT.test(sql) ? `SET sql_mode = '${globalSqlMode}'` : session)
          .then(() => true, (error) => {
            if (mysqlRan) {
              const cls = `SESSION: ${errorClass(String(error))}`
              errorClasses[cls] = (errorClasses[cls] ?? 0) + 1
              errorLines.push(`## line ${statement.line}: ${cls}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
            }
            return false
          })
        drift.note(sql, mysqlRan, pintailRan)
        continue
      }
      // Named prepared statements can mutate fixture tables. Replay their
      // commands on both connections, including table epochs inside SQL text.
      if (/^\s*(?:prepare|execute|deallocate|drop\s+prepare)\b/i.test(sql)) {
        counts.session += 1
        const rewritten = epochs.rewrite(sql)
        await my.query(rewritten).catch(() => {})
        await pt.query(rewritten).catch((error) => {
          const cls = `PREPARED: ${errorClass(String(error))}`
          errorClasses[cls] = (errorClasses[cls] ?? 0) + 1
        })
        continue
      }
      // SELECT INTO assigns connection variables from the same epoch's rows.
      if (/^\s*(?:\(\s*)*(?:select|with)\b/i.test(sql) && /\binto\s+@/i.test(sql)) {
        counts.session += 1
        const rewritten = epochs.rewrite(sql)
        await my.query(rewritten).catch(() => {})
        await pt.query(rewritten).catch(() => {})
        continue
      }
      if (/^\s*drop\s+(?:temporary\s+)?table\b/i.test(sql)) {
        counts.setup += 1
        continue
      }
      if (isQuery(sql)) {
        const id = statementId(name, sql, seen)
        if (VOLATILE.test(sql) || unorderedLimit(sql)) {
          counts.volatile += 1
          continue
        }
        if (statement.masked) {
          counts.skipped += 1
          continue
        }
        const taintedTable = epochs.touchesTainted(sql)
        if (taintedTable) {
          counts.tainted += 1
          continue
        }
        const rewritten = epochs.rewrite(sql)
        let expected: Answer
        try {
          expected = await run(my, rewritten)
        } catch (error) {
          counts['mysql-error'] += 1
          if ((error as { errno?: number }).errno === ER_TOO_BIG_SELECT) refusedIds.push(id)
          continue
        }
        let actual: Answer
        try {
          actual = await run(pt, rewritten)
        } catch (error) {
          counts['pintail-error'] += 1
          const cls = errorClass(String(error))
          errorClasses[cls] = (errorClasses[cls] ?? 0) + 1
          errorLines.push(`## line ${statement.line} (${id}): ${cls}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
          continue
        }
        const ordered = hasOuterOrderBy(sql) && !statement.sorted
        const want = canonicalRows(expected.rows, ordered)
        const got = canonicalRows(actual.rows, ordered)
        const rowsMatch = want.length === got.length && want.every((line, index) => line === got[index])
        const namesMatch = expected.names.join('\t') === actual.names.join('\t')
        if (rowsMatch && namesMatch) {
          counts.exact += 1
          exactIds.push(id)
        } else if (drift.reaches(sql) !== undefined) {
          counts['session-diverged'] += 1
          diffLines.push(`## line ${statement.line} (${id}): not compared, the sessions differ in ${drift.reaches(sql)}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
        } else if (rowsMatch) {
          counts['name-mismatch'] += 1
          diffLines.push(`## line ${statement.line} (${id}): column names\n\n\`\`\`sql\n${sql}\n\`\`\`\nmysql:   ${expected.names.join(' | ')}\npintail: ${actual.names.join(' | ')}\n`)
        } else {
          counts.mismatch += 1
          const firstDiff = want.findIndex((line, index) => line !== got[index])
          diffLines.push(
            `## line ${statement.line} (${id})\n\n\`\`\`sql\n${sql}\n\`\`\`\n${want.length} vs ${got.length} rows, ${ordered ? 'ordered' : 'unordered'} compare\n` +
              `mysql:   ${diffSample(want.slice(Math.max(0, firstDiff), firstDiff + 3)) || '(no rows)'}\n` +
              `pintail: ${diffSample(got.slice(Math.max(0, firstDiff), firstDiff + 3)) || '(no rows)'}\n`,
          )
        }
        continue
      }
      const created = createdTable(sql)
      if (created !== undefined) {
        if (isSimpleCreate(sql) && !/^\s*create\s+temporary/i.test(sql)) {
          epochs.create(created, true)
          const rewritten = epochs.rewrite(sql)
          try {
            await my.query(rewritten)
          } catch {
            // MySQL itself rejects it (engine, option, or syntax the branch lacks).
            epochs.taint(created)
            counts['unsupported-setup'] += 1
            continue
          }
          try {
            await pt.query(rewritten)
            counts.setup += 1
          } catch (error) {
            epochs.taint(created)
            counts['setup-rejected'] += 1
            const cls = `DDL: ${errorClass(String(error))}`
            errorClasses[cls] = (errorClasses[cls] ?? 0) + 1
          }
        } else {
          epochs.create(created, false)
          await my.query(epochs.rewrite(sql)).catch(() => {})
          counts['unsupported-setup'] += 1
        }
        continue
      }
      if (isSimpleInsert(sql)) {
        const target = mutatedTables(sql)[0]
        if (target && (epochs.touchesTainted(target) || inTransaction)) {
          if (inTransaction) epochs.taint(target)
          await my.query(epochs.rewrite(sql)).catch(() => {})
          counts['unsupported-setup'] += 1
          continue
        }
        const rewritten = epochs.rewrite(sql)
        try {
          await my.query(rewritten)
        } catch {
          counts['unsupported-setup'] += 1
          if (target) epochs.taint(target)
          continue
        }
        try {
          await pt.query(rewritten)
          counts.setup += 1
        } catch (error) {
          if (target) epochs.taint(target)
          counts['setup-rejected'] += 1
          const cls = `INSERT: ${errorClass(String(error))}`
          errorClasses[cls] = (errorClasses[cls] ?? 0) + 1
        }
        continue
      }
      // Everything else: run on MySQL so its state stays ahead of ours, and
      // taint whatever it touched so no query compares against it.
      for (const table of mutatedTables(sql)) epochs.taint(table)
      const shape = firstWords(sql)
      if (/^(show|explain|describe|desc|analyze|flush|check|optimize|repair|checksum|lock|unlock|begin|start|commit|rollback|savepoint|release|prepare|execute|deallocate|handler|kill|reset|purge|do|call|help|xa|set global|set password|set @|grant|revoke|create user|drop user|create database|drop database|drop view|drop index|drop procedure|drop function|drop trigger|drop event|install|uninstall|cache|load index|create schema|drop schema|signal|resignal|get diagnostics)\b/.test(shape)) {
        counts.skipped += 1
        if (/^(create database|drop database|create schema|drop schema|kill|shutdown|show|explain|describe|desc|analyze|check|checksum|help)\b/.test(shape)) continue
        await my.query(epochs.rewrite(sql)).catch(() => {})
        // The server's sql_mode is the default a session returns to with
        // `SET sql_mode = DEFAULT`, and Pintail takes its own from
        // configuration, so it cannot follow a global change. Remember what
        // MySQL now holds and hand it to Pintail's session explicitly when
        // the file asks for the default; otherwise the two sessions ran in
        // different modes for the rest of the file.
        if (GLOBAL_SQL_MODE.test(sql)) {
          const [rows] = await my.query('SELECT @@GLOBAL.sql_mode AS mode').catch(() => [[]])
          globalSqlMode = (rows as Array<{ mode?: string }>)[0]?.mode
        }
        continue
      }
      counts['unsupported-setup'] += 1
      await my.query(epochs.rewrite(sql)).catch(() => {})
    }
  } finally {
    await my.end().catch(() => {})
    await pt.end().catch(() => {})
    await root.query(`DROP DATABASE IF EXISTS ${schema}`).catch(() => {})
    await api(`/api/databases/${local.id}`, { method: 'DELETE' }).catch(() => {})
  }
  if (diffLines.length) {
    mkdirSync(diffsDir, { recursive: true })
    writeFileSync(join(diffsDir, `${name}${suffix}.md`), `# ${name}.test\n\n${diffLines.join('\n')}`)
  } else {
    rmSync(join(diffsDir, `${name}${suffix}.md`), { force: true })
  }
  if (errorLines.length) {
    mkdirSync(diffsDir, { recursive: true })
    writeFileSync(join(diffsDir, `${name}${suffix}-errors.md`), `# ${name}.test: statements Pintail could not run\n\n${errorLines.join('\n')}`)
  } else {
    rmSync(join(diffsDir, `${name}${suffix}-errors.md`), { force: true })
  }
  return { file: name, statements: statements.length, counts, parserNote: note, errorClasses, exact: exactIds.sort(), oracleRefused: refusedIds.sort() }
}

/// Files whose mirror stopped following the source (replica mode).
const stalls: string[] = []

/// Statements never sent to the shared source: they would stop, reconfigure
/// or detach the server every other file and the mirror depend on.
const SOURCE_UNSAFE = new RegExp(
  String.raw`^\s*(reset\s+(master|binary|replica|slave|persist)|purge\s|change\s+(master|replication)|start\s+(slave|replica|group_replication)|stop\s|shutdown|restart|kill\s|set\s+(global|persist|@@global|@@persist)|create\s+(database|schema)|drop\s+(database|schema)|alter\s+(database|schema|instance|user)|use\s|flush\s|install\s|uninstall\s|lock\s+instance|unlock\s+instance|xa\s|grant\s|revoke\s|create\s+user|drop\s+user|rename\s+user|set\s+password|binlog\s|clone\s|create\s+(undo\s+)?tablespace|alter\s+(undo\s+)?tablespace|` +
    // Every spelling of the session scope: `SET @@session.sql_log_bin = 0`
    // and `SET @@session.binlog_format` reached the shared source while the
    // check knew only `SET sql_log_bin` and `SET SESSION sql_log_bin`, and
    // either one detaches the source from every mirror following it.
    String.raw`set\s+${SESSION_SCOPE}(sql_log_bin|gtid_next|pseudo_|binlog_format|transaction_isolation))`,
  'i',
)

async function runFileReplica(name: string, text: string, root: mysql.Connection, host: string): Promise<FileResult> {
  const counts = {
    exact: 0, mismatch: 0, 'name-mismatch': 0, 'pintail-error': 0, 'mysql-error': 0, tainted: 0,
    setup: 0, 'setup-rejected': 0, 'unsupported-setup': 0, session: 0, skipped: 0, volatile: 0,
    'replica-lag': 0, 'replica-unsettled': 0, 'session-diverged': 0,
  } satisfies Record<Kind, number>
  const exactIds: string[] = []
  const refusedIds: string[] = []
  const seen = new Map<string, number>()
  const errorClasses: Record<string, number> = {}
  const { statements, note } = parse(text)
  const schema = `mtr_${name.replace(/[^a-z0-9]/gi, '_').toLowerCase()}`.slice(0, 48)
  const diffLines: string[] = []
  const errorLines: string[] = []
  const bump = (cls: string) => (errorClasses[cls] = (errorClasses[cls] ?? 0) + 1)

  await root.query(`DROP DATABASE IF EXISTS ${schema}`)
  await root.query(`CREATE DATABASE ${schema}`)
  await root.query(`CREATE TABLE ${schema}.__mtr_sync (id INT PRIMARY KEY)`)
  const database = await api<{ id: string }>('/api/databases', {
    method: 'POST',
    body: {
      name: schema, dsn: `mysql://root:pintail-root@${host}:${mysqlPort}/${schema}`, mode: 'cdc', keyless_policy: 'auto_resync',
      ...(CASCADE ? { reconcile_interval_seconds: CASCADE_IDLE_INTERVAL_S } : {}),
    },
  })
  const cascadeCounts: Record<CascadeKind, number> = { exact: 0, stale: 0, wrong: 0, 'not-run': 0 }
  type TableRow = { name: string; cascade_reconciled?: boolean; last_reconcile_at?: string | null }
  const tableRows = () => api<TableRow[]>(`/api/tables?db=${database.id}`)
  const setInterval_ = (seconds: number) =>
    api(`/api/databases/${database.id}`, { method: 'PUT', body: { name: schema, mode: 'cdc', reconcile_interval_seconds: seconds } })
  /// Lets the scheduled cascade pass run once over `tables` and waits for
  /// each to record a finished pass. False when one did not in time.
  const forceCascadePass = async (tables: string[]): Promise<boolean> => {
    const before = new Map((await tableRows()).map((t) => [t.name.toLowerCase(), t.last_reconcile_at ?? '']))
    await setInterval_(1)
    const deadline = Date.now() + CASCADE_PASS_BUDGET_MS
    let done = false
    try {
      while (Date.now() < deadline) {
        const now = new Map((await tableRows()).map((t) => [t.name.toLowerCase(), t.last_reconcile_at ?? '']))
        if (tables.every((name) => (now.get(name) ?? '') !== '' && now.get(name) !== before.get(name))) {
          done = true
          break
        }
        await Bun.sleep(100)
      }
    } finally {
      await setInterval_(CASCADE_IDLE_INTERVAL_S)
    }
    return done
  }
  const probe = await api<unknown>(`/api/databases/${database.id}/probe`).catch((error) => String(error))
  const cleanup = async () => {
    await api(`/api/databases/${database.id}`, { method: 'DELETE' }).catch(() => {})
    await root.query(`DROP DATABASE IF EXISTS ${schema}`).catch(() => {})
  }
  type Status = { state: string; tables?: Array<{ name: string; state: string; last_error?: string | null }> }
  const status = () => api<Status>(`/api/databases/${database.id}/snapshot/status`)
  try {
    await api(`/api/databases/${database.id}/snapshot`, { method: 'POST', body: { force: false } })
    const deadline = Date.now() + 120_000
    for (;;) {
      const s = await status()
      if (s.state === 'streaming') break
      if (s.state === 'error' || Date.now() > deadline) {
        const activity = await api<unknown>(`/api/activity?db=${database.id}&limit=6`).catch((error) => String(error))
        throw new Error(`${schema} never reached streaming: ${JSON.stringify(s)} probe=${JSON.stringify(probe).slice(0, 1500)} activity=${JSON.stringify(activity).slice(0, 1500)}`)
      }
      await Bun.sleep(100)
    }
  } catch (error) {
    await cleanup()
    throw error
  }
  const key = await api<{ secret: string }>(`/api/databases/${database.id}/api-keys`, {
    method: 'POST',
    body: { name: 'mtr', scopes: ['query', 'read'] },
  })
  const my = new Side(
    () => textConnection({ host, port: mysqlPort, user: 'root', password: 'pintail-root', database: schema, multipleStatements: false }),
    (threadId) => root.query(`KILL ${threadId}`),
  )
  const pt = new Side(() =>
    textConnection({ host: '127.0.0.1', port: pintailWirePort, user: schema, password: key.secret, database: schema }),
  )
  const run = async (connection: Side, sql: string): Promise<Answer> => {
    const [rows, fields] = await connection.query<mysql.RowDataPacket[][]>({ sql, rowsAsArray: true, timeout: QUERY_TIMEOUT_MS })
    return { names: (fields ?? []).map((field) => field.name), rows: rows as unknown as string[][] }
  }
  // Session-local state the binlog never carries: temporary tables and an
  // open transaction. Queries reading either are not comparable.
  const temporary = new Epochs()
  const drift = new SessionDrift()
  let inTransaction = false
  let marker = 0
  let dirty = false
  let lagging = false
  let stalled = false
  let sinceSync: string[] = []
  let unsettled = new Set<string>()

  /// Writes a marker row and waits for the mirror to show it. Change capture
  /// applies in commit order, so once the marker is visible every statement
  /// before it is too. Tables still rebuilding after a keyless change are
  /// then given the same budget to settle.
  const sync = async () => {
    if (!dirty) return
    if (stalled) {
      lagging = true
      return
    }
    marker += 1
    await root.query(`INSERT INTO ${schema}.__mtr_sync VALUES (${marker})`)
    const deadline = Date.now() + SYNC_TIMEOUT_MS
    lagging = true
    let last = ''
    const started = Date.now()
    while (Date.now() < deadline) {
      try {
        const answer = await run(pt, 'SELECT MAX(id) FROM __mtr_sync')
        last = String(answer.rows[0]?.[0])
        if (Number(answer.rows[0]?.[0] ?? 0) >= marker) {
          lagging = false
          break
        }
      } catch (error) {
        last = String(error)
      }
      await Bun.sleep(25)
    }
    if (DEBUG || lagging) log(`${name}: sync ${marker} ${lagging ? 'TIMED OUT' : 'ok'} after ${Date.now() - started}ms (mirror saw ${last.slice(0, 200)})`)
    if (lagging) {
      // The mirror stopped following the source. Everything after this point
      // would wait out the same timeout, so the file stops comparing and the
      // statements since the last good sync are kept as the reproduction.
      stalled = true
      const [s, activity] = await Promise.all([
        status().catch((error) => String(error)),
        api<unknown>(`/api/activity?db=${database.id}&limit=10`).catch((error) => String(error)),
      ])
      const report =
        `# ${name}.test: the mirror stopped at marker ${marker - 1}\n\n` +
        `Statements sent to the source since the last marker the mirror applied:\n\n\`\`\`sql\n${sinceSync.join(';\n')}\n\`\`\`\n\n` +
        `Snapshot status:\n\n\`\`\`json\n${JSON.stringify(s, null, 2)}\n\`\`\`\n\nActivity:\n\n\`\`\`json\n${JSON.stringify(activity, null, 2)}\n\`\`\`\n`
      mkdirSync(diffsDir, { recursive: true })
      writeFileSync(join(diffsDir, `${name}${suffix}-stall.md`), report)
      stalls.push(name)
    } else {
      sinceSync = []
    }
    unsettled = new Set()
    const repairDeadline = Date.now() + REPAIR_WAIT_MS
    for (;;) {
      const s = await status().catch(() => undefined)
      const tables = (s?.tables ?? []).filter((t) => t.name !== '__mtr_sync')
      // A dropped table is excluded and stays that way; only a copy in
      // progress is worth waiting for.
      unsettled = new Set(tables.filter((t) => t.state !== 'streaming' && t.state !== 'excluded').map((t) => t.name.toLowerCase()))
      const transitional = tables.some((t) => t.state === 'pending' || t.state === 'snapshotting')
      // A quarantined table is recopied at the supervisor's next cycle under
      // the auto_resync policy this harness runs. Give that repair a short
      // budget of its own: a table that never repairs must not hold every
      // later sync for the whole timeout.
      const repairing = tables.some((t) => t.state === 'needs_resync') && Date.now() < repairDeadline
      if ((!transitional && !repairing) || Date.now() > deadline) {
        if (DEBUG && unsettled.size) {
          log(`${name}: unsettled ${tables.filter((t) => unsettled.has(t.name.toLowerCase())).map((t) => `${t.name}=${t.state} (${t.last_error ?? ''})`).join('; ')}`)
        }
        break
      }
      await Bun.sleep(100)
    }
    dirty = lagging
  }

  try {
    for (const statement of statements) {
      const sql = statement.sql
      const shape = firstWords(sql)
      if (SOURCE_UNSAFE.test(sql) || /^(show|explain|describe|desc|analyze|check|checksum|help)\b/.test(shape)) {
        counts.skipped += 1
        continue
      }
      if (/^(begin|start transaction|xa start)/.test(shape) || AUTOCOMMIT_OFF.test(shape)) inTransaction = true
      if (/^(commit|rollback)\b/.test(shape) && !/^rollback to/.test(shape)) inTransaction = false
      if (AUTOCOMMIT_ON.test(shape)) inTransaction = false
      if (isQuery(sql) && !statement.expectError) {
        const id = statementId(name, sql, seen)
        if (VOLATILE.test(sql) || unorderedLimit(sql)) { counts.volatile += 1; continue }
        if (statement.masked) { counts.skipped += 1; continue }
        if (inTransaction || temporary.touchesTainted(sql)) { counts.tainted += 1; continue }
        let expected: Answer
        try {
          expected = await run(my, sql)
        } catch (error) {
          counts['mysql-error'] += 1
          if ((error as { errno?: number }).errno === ER_TOO_BIG_SELECT) refusedIds.push(id)
          if (DEBUG) log(`${name}: line ${statement.line} (${id}) refused by the oracle: ${String(error).slice(0, 200)}`)
          continue
        }
        await sync()
        if (lagging) { counts['replica-lag'] += 1; continue }
        if ([...unsettled].some((table) => new RegExp(String.raw`(?<![\w$.])\x60?${table}\x60?(?![\w$])`, 'i').test(sql))) {
          counts['replica-unsettled'] += 1
          continue
        }
        let actual: Answer
        try {
          actual = await run(pt, sql)
        } catch (error) {
          counts['pintail-error'] += 1
          const cls = errorClass(String(error))
          bump(cls)
          errorLines.push(`## line ${statement.line} (${id}): ${cls}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
          continue
        }
        const ordered = hasOuterOrderBy(sql) && !statement.sorted
        const want = canonicalRows(expected.rows, ordered)
        const got = canonicalRows(actual.rows, ordered)
        const rowsMatch = want.length === got.length && want.every((line, index) => line === got[index])
        const namesMatch = expected.names.join('\t') === actual.names.join('\t')
        if (CASCADE) {
          const touched = (await tableRows())
            .filter((t) => t.cascade_reconciled && new RegExp(String.raw`(?<![\w$.])\x60?${t.name}\x60?(?![\w$])`, 'i').test(sql))
            .map((t) => t.name.toLowerCase())
          if (touched.length) {
            let kind: CascadeKind = 'exact'
            // Rows only: a column-name difference is no cascade's doing.
            if (!rowsMatch) {
              if (!(await forceCascadePass(touched))) kind = 'not-run'
              else {
                const again = canonicalRows((await run(pt, sql).catch(() => ({ names: [], rows: [] }) as Answer)).rows, ordered)
                kind = again.length === want.length && again.every((line, index) => line === want[index]) ? 'stale' : 'wrong'
              }
              diffLines.push(`## line ${statement.line} (${id}): cascade ${kind} on ${touched.join(', ')}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
            }
            cascadeCounts[kind] += 1
            if (DEBUG || kind !== 'exact') log(`${name}: line ${statement.line} cascade ${kind} (${touched.join(', ')})`)
          }
        }
        if (rowsMatch && namesMatch) {
          counts.exact += 1
          exactIds.push(id)
        } else if (drift.reaches(sql) !== undefined) {
          counts['session-diverged'] += 1
          diffLines.push(`## line ${statement.line} (${id}): not compared, the sessions differ in ${drift.reaches(sql)}\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
        } else if (rowsMatch) {
          counts['name-mismatch'] += 1
          diffLines.push(`## line ${statement.line} (${id}): column names\n\n\`\`\`sql\n${sql}\n\`\`\`\nmysql:   ${expected.names.join(' | ')}\npintail: ${actual.names.join(' | ')}\n`)
        } else {
          counts.mismatch += 1
          const firstDiff = want.findIndex((line, index) => line !== got[index])
          diffLines.push(
            `## line ${statement.line} (${id})\n\n\`\`\`sql\n${sql}\n\`\`\`\n${want.length} vs ${got.length} rows, ${ordered ? 'ordered' : 'unordered'} compare\n` +
              `mysql:   ${diffSample(want.slice(Math.max(0, firstDiff), firstDiff + 3)) || '(no rows)'}\n` +
              `pintail: ${diffSample(got.slice(Math.max(0, firstDiff), firstDiff + 3)) || '(no rows)'}\n`,
          )
        }
        continue
      }
      if (isSession(sql)) {
        counts.session += 1
        const mysqlRan = await my.query(sql).then(() => true, () => false)
        const pintailRan = await pt.query(sql).then(() => true, (error) => {
          if (mysqlRan) {
            bump(`SESSION: ${errorClass(String(error))}`)
            errorLines.push(`## line ${statement.line}: session statement refused\n\n\`\`\`sql\n${sql}\n\`\`\`\n`)
          }
          return false
        })
        drift.note(sql, mysqlRan, pintailRan)
        continue
      }
      const temp = /^\s*create\s+temporary\s+table\s+(?:if\s+not\s+exists\s+)?\x60?(\w+)/i.exec(sql)?.[1]
      if (temp) temporary.taint(temp)
      sinceSync.push(sql)
      try {
        await my.query(sql)
        counts.setup += 1
        if (!/^(select|show|explain|describe|desc|analyze|check|checksum|help|do)\b/.test(shape)) dirty = true
      } catch (error) {
        if (DEBUG && !statement.expectError) log(`${name}: line ${statement.line} setup refused by the oracle: ${String(error).slice(0, 200)}`)
        counts[statement.expectError ? 'skipped' : 'unsupported-setup'] += 1
        // A failing statement can still have changed rows (a multi-row
        // INSERT that stops midway without a transaction).
        dirty = true
      }
    }
  } finally {
    await my.end().catch(() => {})
    await pt.end().catch(() => {})
    await cleanup()
  }
  if (diffLines.length) {
    mkdirSync(diffsDir, { recursive: true })
    writeFileSync(join(diffsDir, `${name}${suffix}.md`), `# ${name}.test (${MODE})\n\n${diffLines.join('\n')}`)
  } else {
    rmSync(join(diffsDir, `${name}${suffix}.md`), { force: true })
  }
  if (errorLines.length) {
    mkdirSync(diffsDir, { recursive: true })
    writeFileSync(join(diffsDir, `${name}${suffix}-errors.md`), `# ${name}.test (${MODE}): statements Pintail could not run\n\n${errorLines.join('\n')}`)
  } else {
    rmSync(join(diffsDir, `${name}${suffix}-errors.md`), { force: true })
  }
  return {
    file: name, statements: statements.length, counts, parserNote: note, errorClasses, exact: exactIds.sort(), oracleRefused: refusedIds.sort(),
    ...(CASCADE ? { cascade: cascadeCounts } : {}),
  }
}

// ---------------------------------------------------------------------------
// The server under test

async function buildPintail(): Promise<string> {
  if (process.env.PINTAIL_MTR_BINARY) return resolve(process.env.PINTAIL_MTR_BINARY)
  log('building the release pintail binary')
  await command(['cargo', 'build', '--release', '-p', 'pintail'])
  const metadata = await command(['cargo', 'metadata', '--format-version', '1', '--no-deps'], { quiet: true })
  return join(JSON.parse(metadata.stdout).target_directory, 'release', 'pintail')
}

async function startPintail(binary: string) {
  pintailProcess = Bun.spawn(
    [binary, '--data-dir', pintailDataDir, '--http-bind', `127.0.0.1:${pintailHttpPort}`, '--wire-bind', `127.0.0.1:${pintailWirePort}`],
    {
      cwd: repository,
      // The server's own account of the run, kept beside its diffs rather
      // than discarded. A replay that dies with "connection is in closed
      // state" is the client noticing; the server is the only side that
      // knows WHY it closed, and it says so now - but only if somebody
      // kept the output. Twice in one day that was thrown away.
      // MTR_PINTAIL_LOG=<path> still redirects it somewhere else.
      stdout: Bun.file(process.env.MTR_PINTAIL_LOG ?? join(runDir, 'pintail.log')),
      stderr: Bun.file(process.env.MTR_PINTAIL_LOG ?? join(runDir, 'pintail.log')),
      // A fast supervisor cadence: replica mode waits on it at every sync.
      // The oracle's host runs in UTC, and SYSTEM time zone means the host's
      // zone on both sides, so the server runs in UTC too. The startup SQL
      // mode also matches the oracle, including what SET sql_mode=DEFAULT restores.
      env: { ...process.env, TZ: 'UTC', PINTAIL_SQL_MODE: 'NO_ENGINE_SUBSTITUTION', // `info`, not `error`: a connection that ends because the peer went
      // away while a command ran is reported at info, and that line is the
      // whole answer to why a replay died mid-file. It goes to a file, so
      // the volume costs nothing anyone reads.
      PINTAIL_LOG: process.env.MTR_PINTAIL_LOG_LEVEL ?? 'info', PINTAIL_SUPERVISOR_INTERVAL_MS: process.env.PINTAIL_SUPERVISOR_INTERVAL_MS ?? '200' },
    },
  )
  for (let attempt = 0; attempt < 240; attempt += 1) {
    if (pintailProcess.exitCode !== null) throw new Error(`pintail exited during startup (exit ${pintailProcess.exitCode})`)
    try {
      if ((await fetch(`${pintailUrl}/health`)).ok) return
    } catch {}
    await Bun.sleep(500)
  }
  throw new Error('pintail did not become healthy within 120 seconds')
}

// ---------------------------------------------------------------------------
// Report

function publish(results: FileResult[], mysqlVersion: string) {
  const total = (kind: Kind) => results.reduce((sum, r) => sum + r.counts[kind], 0)
  const compared = total('exact') + total('mismatch') + total('name-mismatch')
  // Every SELECT that was replayed but never compared: Pintail could not run
  // it, its tables had been changed by a statement a local database cannot
  // follow, MySQL itself refused it, or it reads the clock or the session.
  const notCompared =
    total('pintail-error') + total('tainted') + total('mysql-error') + total('volatile') +
    total('replica-lag') + total('replica-unsettled') + total('session-diverged')
  const queries = compared + total('pintail-error') + total('tainted') + total('session-diverged')
  const classes: Record<string, number> = {}
  for (const r of results) for (const [cls, n] of Object.entries(r.errorClasses)) classes[cls] = (classes[cls] ?? 0) + n
  const topClasses = Object.entries(classes).sort((a, b) => b[1] - a[1]).slice(0, 25)
  const lines = [
    `# ${SUITE_NAME === 'mariadb' ? "MariaDB's" : "MySQL's"} regression suite against Pintail`,
    '',
    `Measured ${new Date().toISOString()}: \`${SUITE.dir.join('/')}\` from ${SUITE.repo} at \`${REF.slice(0, 12)}\`, oracle MySQL ${mysqlVersion}, ${results.length} files.`,
    '',
    `Replay mode: ${MODE}. Source commit: ${provenance?.sourceCommit ?? 'unavailable'}; source dirty: ${provenance?.sourceDirty ?? 'unknown'}. Binary SHA-256: ${provenance?.binarySha256 ?? 'unavailable'}.`,
    '',
    // The percentage is of COMPARED statements, and the buckets that never
    // reached a comparison are larger than the shortfall. Both numbers go in
    // the bolded sentence, because that sentence is what gets quoted and
    // "88% of MySQL's suite" is a different and untrue claim.
    `**${total('exact').toLocaleString()} of ${compared.toLocaleString()} compared SELECTs match MySQL byte-for-byte** ` +
      `(${compared ? ((100 * total('exact')) / compared).toFixed(1) : '0'}%; ` +
      `the ${total('session-diverged').toLocaleString()} session-diverged SELECTs are not in that percentage: ` +
      `counted as mismatches it is ${compared + total('session-diverged') ? ((100 * total('exact')) / (compared + total('session-diverged'))).toFixed(1) : '0'}%), ` +
      `**out of ${(compared + notCompared).toLocaleString()} SELECTs replayed** - ` +
      `${notCompared.toLocaleString()} never reached a comparison, so this is a share of what could be compared and not of the suite. ` +
      `${total('mismatch').toLocaleString()} differ in rows, ${total('name-mismatch').toLocaleString()} in column names only. ` +
      `${total('pintail-error').toLocaleString()} SELECTs Pintail could not run, ${total('tainted').toLocaleString()} were not compared because their tables were changed by statements a local database cannot follow, ` +
      `${total('mysql-error').toLocaleString()} failed on MySQL itself, ${total('volatile').toLocaleString()} depend on the clock, session or server and were not compared. ` +
      `${total('replica-lag').toLocaleString()} waited past the replication deadline, ${total('replica-unsettled').toLocaleString()} read unsettled replica tables. ` +
      `${total('session-diverged').toLocaleString()} did not match after Pintail and MySQL disagreed on a session statement, and say nothing while the sessions differ. ` +
      `Fixtures: ${total('setup').toLocaleString()} accepted, ${total('setup-rejected').toLocaleString()} rejected by Pintail, ${total('unsupported-setup').toLocaleString()} outside the replayed subset.`,
    '',
    'Column names are compared with rows. Row order is compared when the outer query has ORDER BY and the test did not ask for sorted results; otherwise rows are compared as multisets.',
    '',
    '| File | Statements | Exact | Mismatch | Names | Pintail error | Tainted | MySQL error | Setup ok | Setup rejected | Unsupported | Session | Skipped | Session diverged |',
    '|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|',
    ...results.map(
      (r) =>
        `| ${r.file}${r.parserNote ? ' †' : ''} | ${r.statements} | ${r.counts.exact} | ${r.counts.mismatch} | ${r.counts['name-mismatch']} | ${r.counts['pintail-error']} | ${r.counts.tainted} | ${r.counts['mysql-error']} | ${r.counts.setup} | ${r.counts['setup-rejected']} | ${r.counts['unsupported-setup']} | ${r.counts.session} | ${r.counts.skipped} | ${r.counts['session-diverged']} |`,
    ),
    '',
    '† the parser dropped trailing lines it could not delimit.',
    '',
    ...(MODE === 'replica'
      ? [
          `## Mirror stalls`,
          '',
          stalls.length
            ? `The mirror stopped following the source in ${stalls.length} files, and each stopped comparing at that point: ${stalls.map((f) => `\`${f}\``).join(', ')}. Reproductions are in \`${relative(repository, diffsDir)}/*-stall.md\`.`
            : 'None: the mirror followed the source through every file.',
          '',
        ]
      : []),
    ...(CASCADE
      ? (() => {
          const sum = (kind: CascadeKind) => results.reduce((n, r) => n + (r.cascade?.[kind] ?? 0), 0)
          return [
            '## Cascade-affected SELECTs',
            '',
            `Compared SELECTs reading a table that an \`ON DELETE/UPDATE CASCADE\` or \`SET NULL\` key acts on: ` +
              `${sum('exact')} exact right after catch-up, ${sum('stale')} stale until one cascade reconciliation pass and exact after it, ` +
              `${sum('wrong')} still different after the pass, ${sum('not-run')} whose pass did not finish within ${CASCADE_PASS_BUDGET_MS} ms.`,
            '',
            '| File | Exact | Stale until reconcile | Wrong after reconcile | Pass not run |',
            '|---|---:|---:|---:|---:|',
            ...results
              .filter((r) => r.cascade && Object.values(r.cascade).some((n) => n > 0))
              .map((r) => `| ${r.file} | ${r.cascade!.exact} | ${r.cascade!.stale} | ${r.cascade!.wrong} | ${r.cascade!['not-run']} |`),
            '',
          ]
        })()
      : []),
    '## What Pintail could not run, by message shape',
    '',
    '| Count | Message |',
    '|---:|---|',
    ...topClasses.map(([cls, n]) => `| ${n} | ${cls.replace(/\|/g, '\\|')} |`),
    '',
    `Per-file diffs for mismatches are written to \`${relative(repository, diffsDir)}/\` (not committed).`,
    '',
  ]
  mkdirSync(ledgerDir, { recursive: true })
  writeFileSync(join(ledgerDir, `results${suffix}.md`), lines.join('\n'))
  writeFileSync(join(runDir, 'results.md'), lines.join('\n'))
  writeFileSync(
    join(ledgerDir, `results${suffix}.json`),
    JSON.stringify(
      { suite: SUITE_NAME, mode: MODE, repo: SUITE.repo, ref: REF, mysqlVersion, provenance, artifacts: relative(repository, runDir), measuredAt: new Date().toISOString(), shard: SHARD ? `${SHARD.index}/${SHARD.count}` : undefined, stalls, totals: { exact: total('exact'), compared, queries, replayed: compared + notCompared, notCompared }, results: results.map(({ exact: _, oracleRefused: __, ...r }) => r) },
      null,
      2,
    ) + '\n',
  )
  writeFileSync(join(runDir, 'results.json'), readFileSync(join(ledgerDir, `results${suffix}.json`)))
}

interface Baseline {
  suite: SuiteName
  ref: string
  oracle: string
  files: Record<string, string[]>
}

/// Records what this run proved exact.
///
/// The baseline is a ratchet, so a run may only ever speak for the files it
/// ran. Writing it from the run alone erased every other file's entry:
/// `MTR_FILES=x MTR_BANK=1` reduced the whole baseline to one file, and so
/// did any run that reached fewer files than the selection - which is how a
/// regression could be banked away instead of caught.
function bank(results: FileResult[], mysqlVersion: string) {
  // A corpus that is not the pinned one numbers its statements differently,
  // so its results cannot join a baseline that describes the pinned one.
  if (LOCAL_DIR) throw new Error('MTR_BANK=1 banks the pinned suite; unset MTR_LOCAL_DIR')
  const previous = existsSync(baselinePath)
    ? (JSON.parse(readFileSync(baselinePath, 'utf8')) as Baseline)
    : undefined
  if (previous && previous.ref !== REF) {
    throw new Error(`the baseline was banked at ${previous.ref.slice(0, 12)}, this run fetches ${REF.slice(0, 12)}; rebank the whole suite`)
  }
  const files: Record<string, string[]> = { ...(previous?.files ?? {}) }
  for (const r of results) {
    if (r.exact.length) files[r.file] = r.exact
    // A file that ran and proved nothing gives up whatever it held: that is
    // the ratchet turning, and the gate reports it as lost statements first.
    else delete files[r.file]
  }
  const baseline: Baseline = { suite: SUITE_NAME, ref: REF, oracle: mysqlVersion, files }
  writeFileSync(baselinePath, JSON.stringify(baseline, null, 1) + '\n')
  const kept = Object.keys(files).length - results.filter((r) => r.exact.length).length
  log(`banked ${Object.values(files).reduce((n, ids) => n + ids.length, 0)} exact statements across ${Object.keys(files).length} files (${kept} carried over from files this run did not run)`)
}

/// Statements the baseline holds as exact that this run did not match.
/// One the oracle refused for its size is not among them: it was not
/// compared, and `refusedStatements` reports it.
function lostStatements(baseline: Baseline, result: FileResult): string[] {
  const now = new Set(result.exact)
  const refused = new Set(result.oracleRefused)
  return (baseline.files[result.file] ?? []).filter((id) => !now.has(id) && !refused.has(id))
}

/// Banked statements the oracle refused for their size in this run.
function refusedStatements(baseline: Baseline, result: FileResult): string[] {
  const refused = new Set(result.oracleRefused)
  return (baseline.files[result.file] ?? []).filter((id) => refused.has(id))
}

function loadBaseline(): Baseline {
  if (!existsSync(baselinePath)) throw new Error(`MTR_GATE=1 needs ${baselinePath}; bank one with MTR_BANK=1`)
  const baseline = JSON.parse(readFileSync(baselinePath, 'utf8')) as Baseline
  if (baseline.ref !== REF) throw new Error(`baseline was banked at ${baseline.ref.slice(0, 12)}, this run fetches ${REF.slice(0, 12)}`)
  return baseline
}

/// `MTR_MERGE=a.json,b.json,...`: the ledgers the n shards of one sharded run
/// wrote, combined into the ledger one whole run would have written. Each
/// shard's own ledger covers only its files, so banking any one of them
/// would publish a fraction of the suite as the whole. Refuses anything that
/// is not exactly shards 1..n of one suite, mode, ref, oracle and commit.
interface ShardLedger {
  suite: string
  mode: string
  ref: string
  mysqlVersion: string
  provenance?: NonNullable<typeof provenance>
  shard?: string
  stalls?: string[]
  results: Omit<FileResult, 'exact' | 'oracleRefused'>[]
}

function mergeShards(paths: string[]) {
  const ledgers = paths.map((path) => JSON.parse(readFileSync(path, 'utf8')) as ShardLedger)
  const first = ledgers[0]
  if (!first) throw new Error('MTR_MERGE names no ledgers')
  for (const [i, l] of ledgers.entries()) {
    const where = paths[i]
    if (l.suite !== SUITE_NAME || l.mode !== MODE || l.ref !== REF) {
      throw new Error(`${where}: ${l.suite}/${l.mode} at ${l.ref.slice(0, 12)}, expected ${SUITE_NAME}/${MODE} at ${REF.slice(0, 12)}`)
    }
    if (l.mysqlVersion !== first.mysqlVersion) throw new Error(`${where}: oracle ${l.mysqlVersion}, first shard ${first.mysqlVersion}`)
    if (!l.provenance?.sourceCommit || l.provenance.sourceDirty !== false) throw new Error(`${where}: no clean source commit recorded`)
    if (l.provenance.sourceCommit !== first.provenance?.sourceCommit) {
      throw new Error(`${where}: commit ${l.provenance.sourceCommit}, first shard ${first.provenance?.sourceCommit}`)
    }
  }
  const count = Number(first.shard?.split('/')[1])
  if (!count) throw new Error(`${paths[0]}: not a shard ledger (no shard recorded)`)
  const shards = new Set(ledgers.map((l) => l.shard))
  const missing = Array.from({ length: count }, (_, i) => `${i + 1}/${count}`).filter((s) => !shards.has(s))
  if (missing.length || ledgers.length !== count) {
    throw new Error(`need shards 1..${count} exactly once; missing ${missing.join(', ') || 'none'}, given ${ledgers.length}`)
  }
  const results = ledgers
    .flatMap((l) => l.results)
    .map((r) => ({ ...r, exact: [], oracleRefused: [] }))
    .sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0))
  const duplicated = results.filter((r, i) => i > 0 && results[i - 1].file === r.file).map((r) => r.file)
  if (duplicated.length) throw new Error(`files in more than one shard: ${duplicated.join(', ')}`)
  // Every shard builds its own binary from the same commit; say so rather
  // than print one shard's hash as if it described all of them.
  const hashes = new Set(ledgers.map((l) => l.provenance!.binarySha256))
  provenance = { ...first.provenance!, binarySha256: hashes.size === 1 ? [...hashes][0] : `${count} shard builds of the same commit` }
  stalls.push(...ledgers.flatMap((l) => l.stalls ?? []))
  mkdirSync(runDir, { recursive: true })
  publish(results, first.mysqlVersion)
  log(`merged ${count} shards: ${results.length} files into results${suffix}.{md,json}`)
}

async function main() {
  if (process.env.MTR_MERGE) return mergeShards(process.env.MTR_MERGE.split(',').filter(Boolean))
  const host = await dockerHost()
  const all = await listTestFiles()
  let selected: string[]
  if (FILES.startsWith('^')) selected = all.filter((name) => new RegExp(FILES).test(name))
  else if (FILES) selected = FILES.split(',').map((name) => name.trim()).filter(Boolean)
  else selected = CASCADE ? all : all.filter((name) => !EXCLUDED_PATTERN.test(name))
  if (CASCADE) {
    // Every candidate is read (and cached) to find the ones that declare
    // an action MySQL performs without row events.
    const declares = new Map<string, boolean>()
    let next = 0
    const candidates = selected
    await Promise.all(Array.from({ length: 16 }, async () => {
      while (next < candidates.length) {
        const name = candidates[next++]
        try {
          declares.set(name, INVISIBLE_FK_ACTION.test(await fetchTestFile(name)))
        } catch (error) {
          log(`${name}: could not fetch (${error instanceof Error ? error.message : String(error)})`)
        }
      }
    }))
    selected = candidates.filter((name) => declares.get(name))
    log(`cascade: ${selected.length} of ${candidates.length} files declare ON DELETE/UPDATE CASCADE or SET NULL: ${selected.join(', ')}`)
  }
  const fullSelection = new Set(selected)
  if (SHARD) {
    if (FILES) throw new Error('MTR_SHARD partitions the whole selection; unset MTR_FILES')
    if (BANK) throw new Error('bank from a whole run, not one shard')
    selected = selected.filter((_, position) => position % SHARD.count === SHARD.index - 1)
  }
  const shardSelection = new Set(selected)
  const baseline = GATE ? loadBaseline() : undefined
  if (baseline && FILES) throw new Error('MTR_GATE=1 runs the whole selection; unset MTR_FILES')
  if (LIMIT > 0) selected = selected.slice(0, LIMIT)
  log(`${selected.length} of ${all.length} main-suite files selected at ${REF}`)
  if (PARSE_ONLY) {
    let totals = { statements: 0, queries: 0, creates: 0, inserts: 0, session: 0, other: 0 }
    for (const name of selected) {
      const { statements, note } = parse(await fetchTestFile(name))
      const c = { queries: 0, creates: 0, inserts: 0, session: 0, other: 0 }
      for (const s of statements) {
        if (isQuery(s.sql)) c.queries += 1
        else if (createdTable(s.sql) !== undefined) c.creates += 1
        else if (isSimpleInsert(s.sql)) c.inserts += 1
        else if (isSession(s.sql)) c.session += 1
        else c.other += 1
      }
      totals = { statements: totals.statements + statements.length, queries: totals.queries + c.queries, creates: totals.creates + c.creates, inserts: totals.inserts + c.inserts, session: totals.session + c.session, other: totals.other + c.other }
      log(`${name}: ${statements.length} statements, ${c.queries} queries, ${c.creates} creates, ${c.inserts} inserts, ${c.session} session, ${c.other} other${note ? ` (${note})` : ''}`)
    }
    log(`total: ${totals.statements} statements, ${totals.queries} queries, ${totals.creates} creates, ${totals.inserts} inserts, ${totals.session} session, ${totals.other} other`)
    return
  }

  log(`starting MySQL oracle ${mysqlName}`)
  await docker(
    // 6 GB: a file that recreates its tables around large INSERT ... SELECT
    // fixtures keeps every generation on the oracle, and at 2 GB MySQL
    // refused the next CREATE with "disk is full" - which tainted the
    // table and dropped its banked statements from the comparison. A tmpfs
    // holds only what is written.
    'run', '--detach', '--name', mysqlName, '--publish', '0:3306', '--tmpfs', '/var/lib/mysql:rw,size=6g',
    '--env', 'MYSQL_ROOT_PASSWORD=pintail-root', ORACLE_IMAGE,
    '--default-time-zone=+00:00', '--sql-mode=NO_ENGINE_SUBSTITUTION', '--max-allowed-packet=256M',
    // Local mode compares answers and never reads a binlog, but MySQL 8.4
    // writes one by default - into the same tmpfs as the data. A file
    // doing enough INSERT ... SELECT fills it, the binlog write fails, and
    // `binlog_error_action` is ABORT_SERVER, so the oracle deliberately
    // stops. Every connection dies with it, including the shared root one,
    // and the replay then fails on the NEXT thing to use it - which is how
    // this read as a lost wire connection. Replica mode needs the binlog
    // and keeps it.
    ...(MODE === 'replica'
      ? ['--server-id=961', '--log-bin=mysql-bin', '--binlog-format=ROW', '--binlog-row-image=FULL']
      : ['--skip-log-bin']),
  )
  mysqlStarted = true
  mysqlHost = host
  mysqlPort = await publishedPort(mysqlName, 3306)
  for (let attempt = 0; ; attempt += 1) {
    try {
      mysqlRoot = await mysql.createConnection({ host, port: mysqlPort, user: 'root', password: 'pintail-root' })
      break
    } catch {
      if (attempt > 240) throw new Error('MySQL did not become ready in time')
      await Bun.sleep(500)
    }
  }
  const [[version]] = await mysqlRoot.query<mysql.RowDataPacket[][]>({ sql: 'SELECT VERSION()', rowsAsArray: true })
  const mysqlVersion = String((version as unknown as string[])[0])
  // The baseline records which oracle proved its statements exact, and
  // `mysql:8.4` is a moving tag. A patch release that changes an answer
  // would otherwise show up as a Pintail regression - the gate cannot tell
  // the two apart, so it says which one this is and asks for a deliberate
  // rebank instead of guessing.
  if (baseline && baseline.oracle !== mysqlVersion) {
    throw new Error(
      `the baseline was banked against MySQL ${baseline.oracle}, this run uses ${mysqlVersion}: ` +
        'the oracle moved. Review the differences and rebank with MTR_BANK=1, or pin MTR_ORACLE_IMAGE to the banked version.',
    )
  }
  const oracleState = MODE === 'local' ? await captureOracleState(mysqlRoot) : undefined
  // Only a file that reaches server-wide state (SERVER_WIDE) can leave the
  // oracle changed for the next one, and such a file replays alone, so the
  // restore runs after it and nowhere else: files replaying side by side
  // each restoring the grant tables collided on their rows.
  const replayFile = async (name: string, text: string, shared: boolean) => {
    try {
      return await (MODE === 'replica' ? runFileReplica : runFile)(name, text, mysqlRoot!, mysqlHost)
    } finally {
      if (shared) await oracleState?.restore()
    }
  }

  const binary = await buildPintail()
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(binary)) hash.update(chunk)
  let sourceCommit: string | null = null
  let sourceDirty: boolean | null = null
  try {
    sourceCommit = (await command(['git', 'rev-parse', 'HEAD'], { quiet: true })).stdout.trim()
    sourceDirty = Boolean((await command(['git', 'status', '--porcelain'], { quiet: true })).stdout.trim())
  } catch {
    log('source provenance unavailable: this checkout has no readable Git metadata')
  }
  provenance = { sourceCommit, sourceDirty, binarySha256: hash.digest('hex') }
  mkdirSync(runDir, { recursive: true })
  writeFileSync(join(runDir, 'run.json'), JSON.stringify({
    suite: SUITE_NAME, mode: MODE, ref: REF, mysqlVersion, provenance,
    selected, excluded: all.filter((name) => !selected.includes(name)),
  }, null, 2) + '\n')
  pintailDataDir = mkdtempSync(join(tmpdir(), 'pintail-mtr-'))
  pintailHttpPort = await freePort()
  pintailWirePort = await freePort()
  pintailUrl = `http://127.0.0.1:${pintailHttpPort}`
  await startPintail(binary)
  token = (
    await api<{ token: string }>('/api/auth/setup', { method: 'POST', auth: false, body: { email: 'mtr@pintail.local', password: 'mtr-gate-password' } })
  ).token

  mkdirSync(diffsDir, { recursive: true })
  // Clear only this run's own diffs: the gate runs the MySQL and MariaDB
  // suites back to back, and wiping the directory would drop the first one's.
  for (const name of selected) {
    for (const tail of ['', '-errors', '-stall']) rmSync(join(diffsDir, `${name}${suffix}${tail}.md`), { force: true })
  }
  const replay = async (name: string, text: string, shared: boolean): Promise<FileResult> => {
    const started = performance.now()
    let result = await replayFile(name, text, shared)
    if (baseline && lostStatements(baseline, result).length) {
      const lost = lostStatements(baseline, result).length
      log(`${name}: ${lost} banked statements not exact; replaying the file once`)
      const again = await replayFile(name, text, shared)
      // The replay exists to absorb a timing flake, so it may only help: a
      // replay that loses more than the first run keeps the first run.
      if (lostStatements(baseline, again).length <= lost) result = again
      else log(`${name}: replay lost ${lostStatements(baseline, again).length}; keeping the first run (diff files are the replay's)`)
    }
    const c = result.counts
    log(
      `${name}: ${c.exact} exact, ${c.mismatch} mismatch, ${c['name-mismatch']} names, ${c['pintail-error']} pintail-error, ${c.tainted} tainted, ${c['session-diverged']} session-diverged ` +
        `(${c.setup} setup ok, ${c['setup-rejected']} rejected) in ${((performance.now() - started) / 1000).toFixed(1)}s`,
    )
    return result
  }

  // Each file owns its schema, its local database and its two connections,
  // so files replay side by side. A file that reaches server-wide state is
  // a barrier (SERVER_WIDE). Replica mode shares one binlog stream across
  // files and stays serial.
  const loaded: Array<{ name: string; text: string; shared: boolean }> = []
  for (const name of selected) {
    try {
      const text = await fetchTestFile(name)
      loaded.push({ name, text, shared: parse(text).statements.some((s) => SERVER_WIDE.test(s.sql)) })
    } catch (error) {
      log(`${name}: could not fetch (${error instanceof Error ? error.message : String(error)})`)
    }
  }
  const jobs = MODE === 'replica' ? 1 : JOBS
  const byName = new Map<string, FileResult>()
  const wall = performance.now()
  let barriers = 0
  for (let start = 0; start < loaded.length; ) {
    if (loaded[start].shared) {
      const file = loaded[start++]
      byName.set(file.name, await replay(file.name, file.text, true))
      barriers += 1
      continue
    }
    let end = start
    while (end < loaded.length && !loaded[end].shared) end += 1
    const batch = loaded.slice(start, end)
    let next = 0
    await Promise.all(
      Array.from({ length: Math.min(jobs, batch.length) }, async () => {
        while (next < batch.length) {
          const file = batch[next++]
          byName.set(file.name, await replay(file.name, file.text, false))
        }
      }),
    )
    start = end
  }
  const results = loaded.map((file) => byName.get(file.name)).filter((result) => result !== undefined)
  log(
    `${results.length} files in ${((performance.now() - wall) / 1000).toFixed(1)}s ` +
      `(${jobs} workers, ${barriers} files alone for server-wide statements)`,
  )
  publish(results, mysqlVersion)
  const exact = results.reduce((s, r) => s + r.counts.exact, 0)
  const compared = results.reduce((s, r) => s + r.counts.exact + r.counts.mismatch + r.counts['name-mismatch'], 0)
  log(`${exact} of ${compared} compared SELECTs exact; report at ${join(ledgerDir, `results${suffix}.md`)}`)
  // Every run leaves its exact set beside the gate evidence, so two runs -
  // two oracle versions, two binaries - can be compared statement by statement.
  mkdirSync(join(repository, 'validate-out', 'mtr'), { recursive: true })
  writeFileSync(
    join(repository, 'validate-out', 'mtr', `exact${suffix}.json`),
    JSON.stringify({ suite: SUITE_NAME, ref: REF, oracle: mysqlVersion, files: Object.fromEntries(results.map((r) => [r.file, r.exact])) }) + '\n',
  )
  // Every run leaves its exact set beside the gate evidence, so two runs -
  // two oracle versions, two binaries - compare statement by statement.
  mkdirSync(join(repository, 'validate-out', 'mtr'), { recursive: true })
  writeFileSync(
    join(repository, 'validate-out', 'mtr', `exact${suffix}.json`),
    JSON.stringify({ suite: SUITE_NAME, ref: REF, oracle: mysqlVersion, files: Object.fromEntries(results.map((r) => [r.file, r.exact])) }) + '\n',
  )
  writeFileSync(join(runDir, 'exact.json'), readFileSync(join(repository, 'validate-out', 'mtr', `exact${suffix}.json`)))
  if (BANK) bank(results, mysqlVersion)
  if (STRICT) {
    const short = (r: FileResult) =>
      r.counts.mismatch + r.counts['name-mismatch'] + r.counts['pintail-error'] + r.counts['replica-lag'] + r.counts['replica-unsettled'] +
      r.counts['session-diverged']
    const failing = results.filter((r) => short(r) > 0)
    for (const r of failing) log(`STRICT: ${r.file}: ${short(r)} statements not exact`)
    if (failing.length || compared === 0) {
      log(`MTR-STRICT-FAIL: ${failing.length} of ${results.length} files hold a statement that is not exact (diffs in ${relative(repository, diffsDir)}/)`)
      process.exitCode = 1
    } else {
      log(`MTR-STRICT-PASS: all ${exact} compared statements of ${results.length} files exact`)
    }
  }
  if (baseline) {
    const ran = new Set(results.map((r) => r.file))
    // A shard answers for its own files, and the first shard also for
    // banked files no shard selects - or those would go unchecked.
    const owned = (file: string) =>
      !SHARD || shardSelection.has(file) || (SHARD.index === 1 && !fullSelection.has(file))
    const missing = Object.keys(baseline.files).filter((file) => owned(file) && !ran.has(file))
    const lost = results.flatMap((r) => lostStatements(baseline, r).map((id) => `${r.file}:${id}`))
    const banked = Object.entries(baseline.files)
      .filter(([file]) => owned(file))
      .reduce((n, [, ids]) => n + ids.length, 0)
    for (const file of missing) log(`GATE: ${file} holds banked statements and did not run`)
    for (const entry of lost) log(`GATE: lost ${entry}`)
    for (const r of results) {
      for (const id of refusedStatements(baseline, r)) log(`GATE: not compared ${r.file}:${id} - the oracle refused it under its own MAX_JOIN_SIZE`)
    }
    if (missing.length || lost.length) {
      log(`MTR-GATE-FAIL: ${lost.length} of ${banked} banked statements regressed, ${missing.length} files missing (diffs in ${relative(repository, diffsDir)}/)`)
      process.exitCode = 1
    } else {
      log(`MTR-GATE-PASS: all ${banked} banked statements exact; ${exact - banked} newly exact${exact > banked ? ' - bank them with MTR_BANK=1' : ''}`)
    }
  }
}

async function teardown() {
  await mysqlRoot?.end().catch(() => {})
  if (pintailProcess) pintailProcess.kill()
  if (mysqlStarted) await docker('rm', '--force', '--volumes', mysqlName).catch(() => {})
  if (pintailDataDir) rmSync(pintailDataDir, { recursive: true, force: true })
}

try {
  await main()
} catch (error) {
  // With the stack: the message alone says a connection was closed and not
  // which of the harness's connections, or where it was used after closing.
  console.error(`[mtr] FAILED: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`)
  process.exitCode = 1
} finally {
  await teardown()
}
