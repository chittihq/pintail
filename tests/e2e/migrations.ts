/// Differential gate for schema migrations under a live mirror.
///
/// An `ALTER TABLE` reaches a replica as one DDL statement and nothing else.
/// The source rewrites the stored values the change affects - clipping a
/// narrowed integer, truncating a shrunk string, zeroing a datetime that left
/// the epoch window, recomputing a generated column - and emits no row event
/// for any of it. A mirror that adopts the new declaration in place therefore
/// keeps the pre-ALTER values, and nothing later corrects them.
///
/// Every case here runs one migration family against a table that is already
/// streaming, and then asks the three questions that catch it:
///
///   1. do the rows nobody touched still read the way the source reads them,
///   2. do the writes that follow the migration land correctly, and
///   3. does a restart - which reloads the replica from what was written to
///      disk rather than from memory - still agree?
///
/// Checking only the rows written after the migration passes every one of
/// these cases while the table is wrong, which is precisely the failure this
/// gate exists to refuse.
///
/// Run: `bun run tests/e2e/migrations.ts`. `PINTAIL_E2E_BINARY` points it at an
/// already-built binary, which is how one source container serves a before and
/// after comparison of the same cases.
import { Database } from 'bun:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import mysql from 'mysql2/promise'
import {
  command,
  docker,
  dockerHost,
  dsnHost,
  publishedPort,
  freePort,
  waitForMysql,
  diffRows,
} from './lib'

const repository = resolve(import.meta.dir, '..', '..')
const DATABASE = 'pintail_migrations'
const CONTAINER = process.env.PINTAIL_MIGRATIONS_MYSQL ?? 'pintail-migrations-mysql'
const SUPERVISOR_MS = process.env.PINTAIL_E2E_SUPERVISOR_MS ?? '2500'
/// A refused migration quarantines the table and the supervisor resyncs it;
/// the copies here are a handful of rows, so the wait is for the cadence.
const CONVERGE_MS = Number(process.env.PINTAIL_MIGRATIONS_CONVERGE_MS ?? 90_000)
/// The end of any one wait, however much the stream and the copies move.
const WAIT_LIMIT_MS = Number(process.env.PINTAIL_MIGRATIONS_WAIT_LIMIT_MS ?? 600_000)
/// The source's `binlog_row_metadata`. MINIMAL is what deployed sources run
/// and the gate's default; FULL puts column names in every row event.
const ROW_METADATA = process.env.PINTAIL_MIGRATIONS_ROW_METADATA ?? 'MINIMAL'
/// `mariadb` runs the source as MariaDB, whose server takes other flags and
/// whose tables the mirror reads through a different catalogue path.
const FLAVOR = process.env.PINTAIL_MIGRATIONS_FLAVOR ?? 'mysql'
const SOURCE_IMAGE = process.env.PINTAIL_E2E_MYSQL_IMAGE ?? (FLAVOR === 'mariadb' ? 'mariadb:11.4' : 'mysql:8.4')
/// A pattern over case names: only the matching cases run. For a quick
/// look at a few families, or at a flavor some families do not apply to.
const ONLY = process.env.PINTAIL_MIGRATIONS_ONLY ? new RegExp(process.env.PINTAIL_MIGRATIONS_ONLY, 'i') : undefined

/// One migration family, as an operator would run it.
///
/// `rewrites` records what MySQL 8.4 was measured to do to the rows already
/// stored: `true` when the ALTER changes at least one of them. It is not an
/// assertion about Pintail - the replica has to match the source either way -
/// but it says which cases can only pass by noticing the rewrite.
type Case = {
  name: string
  /// Columns after `id`, as the table is first created.
  before: string
  /// The seed rows, `(id, value)` literals.
  rows: string[]
  /// The migration itself.
  alter: string
  /// Writes issued after the migration, through the new declaration: one
  /// INSERT and one UPDATE, so the row path is exercised on both sides of the
  /// change. `{t}` is the table.
  writes: string[]
  /// Whether the migration rewrites values already stored at the source.
  rewrites: boolean
  /// What to select when comparing, when `id, v` would compare a rendering
  /// difference rather than the migration.
  projection?: string
  /// Whether the mirror is expected to take the table out of service and
  /// copy it again. Matching the source is not enough on its own: a table
  /// that is recopied matches too, after minutes of refusing queries on a
  /// large one. Unset, the case fails on a recopy when the source rewrote
  /// nothing.
  recopies?: boolean
}

const cases: Case[] = [
  {
    name: 'integer width narrows',
    before: 'v BIGINT NULL',
    rows: ["(1, 100000)", "(2, -100000)", "(3, 7)"],
    alter: 'MODIFY v SMALLINT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 123)",
      "UPDATE {t} SET v = 456 WHERE id = 3",
    ],
    rewrites: true,
  },
  {
    name: 'integer width widens',
    before: 'v INT NULL',
    rows: ["(1, 2147483647)", "(2, -2147483648)"],
    alter: 'MODIFY v BIGINT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 9223372036854775807)",
      "UPDATE {t} SET v = -9223372036854775808 WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'signedness changes',
    before: 'v INT NULL',
    rows: ["(1, -5)", "(2, 5)"],
    alter: 'MODIFY v INT UNSIGNED NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 4294967295)",
      "UPDATE {t} SET v = 17 WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'decimal digits shrink',
    before: 'v DECIMAL(14,4) NULL',
    rows: ["(1, 12.3456)", "(2, -9999999.9999)"],
    alter: 'MODIFY v DECIMAL(10,1) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 5.5)",
      "UPDATE {t} SET v = -1.4 WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'decimal digits grow',
    before: 'v DECIMAL(12,2) NULL',
    rows: ["(1, 12.34)", "(2, -9999999999.99)"],
    alter: 'MODIFY v DECIMAL(14,2) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 123456789012.34)",
      "UPDATE {t} SET v = -0.01 WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'decimal becomes double',
    before: 'v DECIMAL(20,4) NULL',
    rows: ["(1, 1234567890123456.1234)", "(2, -0.5)"],
    alter: 'MODIFY v DOUBLE NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 0.5)",
      "UPDATE {t} SET v = 2.25 WHERE id = 2",
    ],
    rewrites: true,
  },
  // FLOAT has no case here. A FLOAT column does not mirror even before a
  // migration - the source renders 1234.5678 as 1234.57 and the replica as
  // 1234.5677 (docs/limitations.md) - so a table built on one could only ever
  // report that older divergence, never what the migration did to it.
  {
    name: 'varchar capacity shrinks',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'abcdefghijklmnopqrstuvwxyz')", "(2, 'short')"],
    alter: 'MODIFY v VARCHAR(8) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'newvalue')",
      "UPDATE {t} SET v = 'tiny' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'varchar becomes fixed-width char',
    before: 'v VARCHAR(10) NULL',
    // The trailing spaces are the point: CHAR strips them and VARCHAR does
    // not, so the width never changes while the value does.
    rows: ["(1, 'abc   ')", "(2, 'plain')"],
    alter: 'MODIFY v CHAR(10) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'fresh')",
      "UPDATE {t} SET v = 'second' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'varbinary becomes fixed-width binary',
    before: 'v VARBINARY(4) NULL',
    rows: ["(1, X'0011')", "(2, X'AABBCCDD')"],
    alter: 'MODIFY v BINARY(4) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, X'01')",
      "UPDATE {t} SET v = X'02' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'char becomes varchar',
    before: 'v CHAR(10) NULL',
    rows: ["(1, 'abc')", "(2, 'plain')"],
    alter: 'MODIFY v VARCHAR(10) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'trailing  ')",
      "UPDATE {t} SET v = 'second' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'varchar becomes longtext',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'abcdefghijklmnopqrstuvwxyz')", "(2, 'emoji 🦆 café')"],
    alter: 'MODIFY v LONGTEXT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, REPEAT('y', 600))",
      "UPDATE {t} SET v = 'replaced 🦆' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'text family shrinks',
    before: 'v TEXT NULL',
    rows: ["(1, REPEAT('x', 400))", "(2, 'small')"],
    alter: 'MODIFY v TINYTEXT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'fresh')",
      "UPDATE {t} SET v = 'rewritten' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'varchar becomes int',
    before: 'v VARCHAR(16) NULL',
    // Row 1 is the witness, so it holds the value the conversion mangles.
    rows: ["(1, 'abc')", "(2, '42')", "(3, '7.9')"],
    alter: 'MODIFY v INT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 11)",
      "UPDATE {t} SET v = 12 WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'text becomes blob',
    before: 'v TEXT CHARACTER SET utf8mb4 NULL',
    rows: ["(1, 'café')", "(2, 'plain')"],
    alter: 'MODIFY v BLOB NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, X'00FF10')",
      "UPDATE {t} SET v = X'DEADBEEF' WHERE id = 2",
    ],
    rewrites: false,
    // Stored bytes stay, but the mirror keeps another type for them.
    recopies: true,
  },
  {
    name: 'latin1 becomes utf8mb4',
    before: 'v VARCHAR(32) CHARACTER SET latin1 NULL',
    rows: ["(1, _latin1 0xE9)", "(2, 'plain')"],
    alter: 'MODIFY v VARCHAR(32) CHARACTER SET utf8mb4 NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'après 🦆')",
      "UPDATE {t} SET v = 'changé' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'collation becomes case sensitive',
    before: 'v VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NULL',
    rows: ["(1, 'Apple')", "(2, 'apple')"],
    alter: 'MODIFY v VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'APPLE')",
      "UPDATE {t} SET v = 'ApPlE' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'datetime becomes timestamp',
    before: 'v DATETIME NULL',
    // Two of these sit outside the epoch window the source stores a TIMESTAMP
    // in, and the conversion zeroes them.
    rows: ["(1, '1960-01-01 00:00:00')", "(2, '2099-01-01 00:00:00')", "(3, '2025-01-01 00:00:00')"],
    alter: 'MODIFY v TIMESTAMP NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, '2030-03-03 03:03:03')",
      "UPDATE {t} SET v = '2001-02-03 04:05:06' WHERE id = 3",
    ],
    rewrites: true,
  },
  {
    name: 'timestamp becomes datetime',
    before: 'v TIMESTAMP NULL',
    rows: ["(1, '2025-06-01 12:00:00')", "(2, '1999-12-31 23:59:59')"],
    alter: 'MODIFY v DATETIME NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, '1935-01-01 00:00:00')",
      "UPDATE {t} SET v = '2050-01-01 00:00:00' WHERE id = 2",
    ],
    rewrites: false,
    // Stored bytes stay, but the mirror keeps another type for them.
    recopies: true,
  },
  {
    name: 'datetime loses fractional seconds',
    before: 'v DATETIME(6) NULL',
    rows: ["(1, '2025-06-01 12:00:00.654321')", "(2, '2000-01-01 00:00:00.000001')"],
    alter: 'MODIFY v DATETIME(0) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, '2025-07-07 07:07:07')",
      "UPDATE {t} SET v = '2026-08-08 08:08:08' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'datetime becomes date',
    before: 'v DATETIME NULL',
    rows: ["(1, '2025-06-01 12:34:56')", "(2, '1999-11-11 11:11:11')"],
    alter: 'MODIFY v DATE NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, '2027-09-09')",
      "UPDATE {t} SET v = '2028-10-10' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'enum members reorder',
    before: "v ENUM('alpha','beta','gamma') NULL",
    rows: ["(1, 'alpha')", "(2, 'beta')", "(3, 'gamma')"],
    alter: "MODIFY v ENUM('gamma','beta','alpha') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'beta')",
      "UPDATE {t} SET v = 'gamma' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'enum member is dropped',
    before: "v ENUM('alpha','beta','gamma') NULL",
    // Row 1 holds the member the migration drops.
    rows: ["(1, 'beta')", "(2, 'alpha')", "(3, 'gamma')"],
    alter: "MODIFY v ENUM('alpha','gamma') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'gamma')",
      "UPDATE {t} SET v = 'alpha' WHERE id = 3",
    ],
    rewrites: true,
  },
  {
    name: 'enum member is renamed',
    before: "v ENUM('draft','sent') NULL",
    // Row 1 holds the member the rename removes.
    rows: ["(1, 'draft')", "(2, 'sent')"],
    alter: "MODIFY v ENUM('pending','sent') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'pending')",
      "UPDATE {t} SET v = 'pending' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'enum member is appended',
    before: "v ENUM('alpha','beta') NULL",
    rows: ["(1, 'alpha')", "(2, 'beta')"],
    alter: "MODIFY v ENUM('alpha','beta','gamma') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'gamma')",
      "UPDATE {t} SET v = 'gamma' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'set members reorder',
    before: "v SET('a','b','c') NULL",
    // Row 1 holds more than one member, which is what a reorder re-renders.
    rows: ["(1, 'b,c')", "(2, 'a')", "(3, 'a,b,c')"],
    alter: "MODIFY v SET('c','b','a') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'a,c')",
      "UPDATE {t} SET v = 'b,c' WHERE id = 3",
    ],
    rewrites: true,
  },
  {
    name: 'set member is appended',
    before: "v SET('a','b') NULL",
    rows: ["(1, 'a,b')", "(2, 'b')"],
    alter: "MODIFY v SET('a','b','c') NULL",
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 'a,c')",
      "UPDATE {t} SET v = 'a,b,c' WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'bit width narrows',
    before: 'v BIT(16) NULL',
    rows: ["(1, b'1111111111111111')", "(2, b'1')"],
    alter: 'MODIFY v BIT(4) NULL',
    // A BIT column reaches a MySQL client as raw bytes and reaches a Pintail
    // client as an integer (docs/limitations.md), so the comparison asks both
    // sides for the number and keeps this case about the migration.
    projection: 'id, v + 0 AS v',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, b'1010')",
      "UPDATE {t} SET v = b'11' WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'nullable becomes not null',
    before: 'v INT NULL',
    rows: ['(1, NULL)', '(2, 5)'],
    alter: 'MODIFY v INT NOT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, 9)",
      "UPDATE {t} SET v = 8 WHERE id = 2",
    ],
    rewrites: true,
  },
  {
    name: 'not null becomes nullable',
    before: 'v INT NOT NULL',
    rows: ['(1, 1)', '(2, 5)'],
    alter: 'MODIFY v INT NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, NULL)",
      "UPDATE {t} SET v = NULL WHERE id = 2",
    ],
    rewrites: false,
  },
  {
    name: 'varbinary capacity shrinks',
    before: 'v VARBINARY(16) NULL',
    rows: ["(1, X'0011223344556677')", "(2, X'01')"],
    alter: 'MODIFY v VARBINARY(4) NULL',
    writes: [
      "INSERT INTO {t} (id, v) VALUES (90, X'AABB')",
      "UPDATE {t} SET v = X'CC' WHERE id = 2",
    ],
    rewrites: true,
  },
]

/// Generated columns need a base column to compute from, so they are their own
/// shape rather than a `Case`.
const generatedCases = [
  {
    name: 'stored generated expression changes',
    kind: 'STORED',
    before: '(base * 2)',
    after: '(base * 100)',
  },
  {
    name: 'virtual generated expression changes',
    kind: 'VIRTUAL',
    before: '(base + 1)',
    after: '(base + 1000)',
  },
]

/// Columns added to a table the mirror already holds. The source fills every
/// row it has - with the default, the type's implicit value, or the time the
/// statement ran - and sends no row event for any of it. `inPlace` says how
/// the mirror is expected to take the change: by recording the fill and
/// evolving the table where it can reproduce the value exactly, by recopying
/// the table where it cannot. Either way the table has to match the source.
type AddedCase = {
  name: string
  /// Statements run before the ALTERs on the same session, such as its
  /// time zone; the session is put back to UTC afterwards.
  session?: string[]
  /// One or more `ALTER TABLE` bodies, run back to back.
  alters: string[]
  /// Whole statements run after them as written, `{t}` the table: for
  /// the shapes a body after `ALTER TABLE t` cannot spell.
  statements?: string[]
  /// Compared columns; the table starts as `(id, d)`.
  projection: string
  /// Whether the change is adopted in place. Unset for several statements
  /// run back to back: the mirror reads the first with the next already
  /// run at the source, so whether it copies the table again depends on
  /// timing; only the rows are judged.
  inPlace?: boolean
}

const addedCases: AddedCase[] = [
  {
    name: 'text defaults placed first and after a column',
    alters: [
      "ADD COLUMN scope VARCHAR(10) NOT NULL DEFAULT 'all' AFTER d, " +
        "ADD COLUMN note VARCHAR(10) NULL DEFAULT 'none ', " +
        "ADD COLUMN code CHAR(6) NOT NULL DEFAULT 'ab' FIRST",
    ],
    projection: 'id, d, scope, note, code',
    inPlace: true,
  },
  {
    name: 'a latin1 text default',
    alters: ["ADD COLUMN label VARCHAR(10) CHARACTER SET latin1 DEFAULT 'café'"],
    projection: 'id, d, label',
    inPlace: true,
  },
  {
    name: 'enum and set defaults',
    alters: [
      "ADD COLUMN tier ENUM('low','mid','high') NOT NULL DEFAULT 'mid', " +
        "ADD COLUMN flags SET('a','b','c') DEFAULT 'c,a', " +
        "ADD COLUMN kind ENUM('p','q') NOT NULL",
    ],
    projection: 'id, d, tier, flags, kind',
    inPlace: true,
  },
  {
    name: 'numeric defaults',
    alters: [
      'ADD COLUMN price DECIMAL(8,3) DEFAULT 1.5, ADD COLUMN small TINYINT DEFAULT -5, ' +
        'ADD COLUMN big BIGINT UNSIGNED DEFAULT 18446744073709551615, ' +
        'ADD COLUMN ratio DOUBLE DEFAULT 0.0025, ADD COLUMN weight FLOAT DEFAULT 1.5, ' +
        'ADD COLUMN flag BOOL NOT NULL DEFAULT TRUE, ADD COLUMN zero INT NOT NULL',
    ],
    projection: 'id, d, price, small, big, ratio, weight, flag, zero',
    inPlace: true,
  },
  {
    // The catalogue prints this default as 1.12346; only the statement says
    // which single-precision value was stored.
    name: 'a float default with more digits than the catalogue prints',
    alters: ['ADD COLUMN weight FLOAT DEFAULT 1.123456789'],
    projection: 'id, d, ROUND(weight, 7)',
    inPlace: true,
  },
  {
    name: 'bit and hex defaults the catalogue spells another way',
    alters: [
      "ADD COLUMN mask BIT(8) DEFAULT b'00000001', ADD COLUMN flag TINYINT NOT NULL DEFAULT b'0', " +
        'ADD COLUMN sixteen INT DEFAULT 0x10',
    ],
    projection: 'id, d, mask + 0, flag, sixteen',
    inPlace: true,
  },
  {
    name: 'bit and binary defaults',
    alters: [
      "ADD COLUMN mask BIT(5) DEFAULT b'101', ADD COLUMN tag BINARY(4) DEFAULT 'ab', " +
        "ADD COLUMN raw VARBINARY(8) DEFAULT 'xy', ADD COLUMN blank VARBINARY(8) NOT NULL",
    ],
    projection: 'id, d, mask + 0, HEX(tag), HEX(raw), HEX(blank)',
    inPlace: true,
  },
  {
    name: 'calendar and clock literal defaults',
    alters: [
      "ADD COLUMN due DATE DEFAULT '2020-02-29', " +
        "ADD COLUMN at DATETIME(3) DEFAULT '2020-01-02 03:04:05.123456', " +
        "ADD COLUMN span TIME(2) DEFAULT '-12:34:56.789', ADD COLUMN yr YEAR DEFAULT 1999",
    ],
    projection: 'id, d, due, at, span, yr',
    inPlace: true,
  },
  {
    // The source's sql_mode here admits the zero date.
    name: 'zero-date defaults and implicit zero dates',
    alters: [
      "ADD COLUMN z DATE NOT NULL DEFAULT '0000-00-00', " +
        "ADD COLUMN zt DATETIME(2) DEFAULT '0000-00-00 00:00:00', " +
        'ADD COLUMN day DATE NOT NULL, ADD COLUMN tick TIMESTAMP NOT NULL',
    ],
    projection: 'id, d, z, zt, day, tick',
    inPlace: true,
  },
  {
    // Read in the statement's zone, across a repeated hour.
    name: 'timestamp literal defaults in a daylight-saving zone',
    session: ["SET time_zone = 'America/New_York'"],
    alters: [
      "ADD COLUMN opened TIMESTAMP NULL DEFAULT '2021-11-07 01:30:00', " +
        "ADD COLUMN closed TIMESTAMP NULL DEFAULT '2021-07-01 12:00:00'",
    ],
    projection: 'id, d, opened, closed',
    inPlace: true,
  },
  {
    name: 'current timestamp defaults in UTC',
    session: ["SET time_zone = '+00:00'"],
    alters: [
      'ADD COLUMN c0 TIMESTAMP DEFAULT CURRENT_TIMESTAMP, ' +
        'ADD COLUMN c3 TIMESTAMP(3) DEFAULT CURRENT_TIMESTAMP(3), ' +
        'ADD COLUMN l0 DATETIME DEFAULT CURRENT_TIMESTAMP, ' +
        'ADD COLUMN l6 DATETIME(6) DEFAULT CURRENT_TIMESTAMP(6)',
    ],
    projection: 'id, d, c0, c3, l0, l6',
    inPlace: true,
  },
  {
    name: 'current timestamp defaults in a daylight-saving zone',
    session: ["SET time_zone = 'America/New_York'"],
    alters: [
      'ADD COLUMN c6 TIMESTAMP(6) DEFAULT CURRENT_TIMESTAMP(6), ' +
        'ADD COLUMN l0 DATETIME DEFAULT NOW(), ' +
        'ADD COLUMN l3 DATETIME(3) DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3)',
    ],
    projection: 'id, d, c6, l0, l3',
    inPlace: true,
  },
  {
    name: 'a column added and dropped again',
    alters: ["ADD COLUMN gone INT NOT NULL DEFAULT 7", 'DROP COLUMN gone'],
    projection: 'id, d',
  },
  {
    // The source keeps the first default in the rows the ADD filled; the
    // mirror usually reads the ADD after the second ALTER has run.
    name: 'a column added and given a new default',
    alters: [
      "ADD COLUMN state VARCHAR(8) NOT NULL DEFAULT 'new'",
      "ALTER COLUMN state SET DEFAULT 'old'",
    ],
    projection: 'id, d, state',
  },
  {
    name: 'columns added in turn, first and after',
    alters: [
      'ADD COLUMN p1 INT NOT NULL DEFAULT 1',
      "ADD COLUMN p2 VARCHAR(4) DEFAULT 'two' FIRST",
      'ADD COLUMN p3 INT DEFAULT 3 AFTER id',
    ],
    projection: 'id, d, p1, p2, p3',
  },
  {
    name: 'an expression default',
    alters: ["ADD COLUMN token VARCHAR(40) DEFAULT (CONCAT('a', 'b'))"],
    projection: 'id, d, token',
    inPlace: false,
  },
  {
    name: 'a json expression default',
    alters: ['ADD COLUMN doc JSON DEFAULT (JSON_ARRAY())'],
    projection: 'id, d, doc',
    inPlace: false,
  },
  {
    name: 'a stored generated column',
    alters: ['ADD COLUMN twice INT AS (d * 2) STORED'],
    projection: 'id, d, twice',
    inPlace: false,
  },
  {
    name: 'a virtual generated column',
    alters: ['ADD COLUMN half INT AS (d DIV 2) VIRTUAL'],
    // MariaDB's mirror does not hold a VIRTUAL column.
    projection: FLAVOR === 'mariadb' ? 'id, d' : 'id, d, half',
    // MySQL writes its values into every row image, and the rows already
    // copied need them. MariaDB leaves them out and the mirror holds no such
    // column, so no line says how it was taken there.
    inPlace: FLAVOR === 'mariadb' ? undefined : false,
  },
  // A migration tool tags its statements and wraps them as it likes; the
  // source logs them as sent.
  {
    name: 'a statement led by a comment',
    alters: [],
    statements: ['/* step 4 */ ALTER TABLE {t} ADD COLUMN extra INT NULL'],
    projection: 'id, d, extra',
    inPlace: true,
  },
  {
    name: 'a comment between the opening words',
    alters: [],
    statements: ['alter /* tool */ table {t} add column extra int null'],
    projection: 'id, d, extra',
    inPlace: true,
  },
  {
    name: 'a line break between the opening words',
    alters: [],
    statements: ['ALTER\r\n  TABLE {t}\r\n  ADD COLUMN extra INT NULL -- last'],
    projection: 'id, d, extra',
    inPlace: true,
  },
  {
    // The second statement lands before the stream has read the first, so
    // the first is read against a table that has moved on: its text column
    // takes its character set from what the source still shows for it.
    name: 'two text columns added back to back',
    alters: [
      'ADD COLUMN first_note VARCHAR(255) NULL AFTER d',
      'ADD COLUMN second_note VARCHAR(255) NULL AFTER first_note, ADD COLUMN third_note TEXT NULL',
    ],
    projection: 'id, d, first_note, second_note, third_note',
  },
  {
    name: 'a column and its index in one statement',
    alters: [
      "ADD COLUMN `owner_id` BIGINT NULL COMMENT 'ref' AFTER `d`, " +
        'ADD INDEX `ix_owner` (`owner_id`), ALGORITHM=INPLACE, LOCK=NONE',
    ],
    projection: 'id, d, owner_id',
    inPlace: true,
  },
  {
    name: 'a column and a unique key over it in one statement',
    alters: ['ADD COLUMN extra INT NULL, ADD UNIQUE KEY uq_extra (extra)'],
    projection: 'id, d, extra',
    // A unique key can become what identifies a row: copied again.
    inPlace: false,
  },
  {
    name: 'a nullable column beside ALGORITHM',
    alters: ['ADD COLUMN extra INT DEFAULT NULL, ALGORITHM=INSTANT'],
    projection: 'id, d, extra',
    inPlace: true,
  },
  {
    name: 'a text column placed after another beside ALGORITHM',
    alters: [
      'ADD COLUMN label VARCHAR(100) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci ' +
        'DEFAULT NULL AFTER d, ALGORITHM=INSTANT',
    ],
    projection: 'id, d, label',
    inPlace: true,
  },
]

/// Declarations that permit a rewrite of stored values, run over rows that
/// decide whether there was one. The source rewrites the values the new
/// declaration cannot hold and no others; a mirror that has stored every
/// change before the statement holds the same rows, so it can read whether
/// any of them was rewritten. `path` says how it is expected to take the
/// change: in place when none was, by recopying the table when one was.
/// `not quarantined` is for a change that rewrites nothing and so prints no
/// adoption line: the table only has to stay in service.
/// A case without it only has to match the source.
type NarrowedCase = {
  name: string
  before: string
  rows: string[]
  /// Writes the stream carries ahead of the migration, `{t}` the table.
  streamed?: string[]
  alters: string[]
  writes: string[]
  path?: 'in place' | 'recopy' | 'not quarantined'
  projection?: string
}

const narrowedCases: NarrowedCase[] = [
  {
    name: 'not null over a column holding no null',
    before: 'v INT NULL',
    rows: ['(1, 5)', '(2, 0)'],
    alters: ['MODIFY v INT NOT NULL'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'in place',
  },
  {
    name: 'integer narrows around values that fit',
    before: 'v BIGINT NULL',
    rows: ['(1, 32767)', '(2, -32768)', '(3, NULL)'],
    alters: ['MODIFY v SMALLINT NULL'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 123)', 'UPDATE {t} SET v = 456 WHERE id = 2'],
    path: 'in place',
  },
  {
    name: 'integer narrows around a row the stream carried just before',
    before: 'v BIGINT NULL',
    rows: ['(1, 7)', '(2, 8)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 100000)'],
    alters: ['MODIFY v SMALLINT NULL'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 123)', 'UPDATE {t} SET v = 456 WHERE id = 2'],
    path: 'recopy',
  },
  {
    name: 'varchar shrinks around values that fit',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, '🦆🦆🦆🦆🦆🦆🦆é')", "(2, 'ab   ')", "(3, 'abcdefgh')"],
    alters: ['MODIFY v VARCHAR(8) NULL'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, 'newvalue')", "UPDATE {t} SET v = 'tiny' WHERE id = 2"],
    path: 'in place',
  },
  {
    name: 'varchar shrinks around a value one character too long',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'abcdefghi')", "(2, 'ab')"],
    alters: ['MODIFY v VARCHAR(8) NULL'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, 'newvalue')", "UPDATE {t} SET v = 'tiny' WHERE id = 2"],
    path: 'recopy',
  },
  {
    name: 'text family shrinks around values that fit',
    before: 'v TEXT NULL',
    rows: ["(1, REPEAT('é', 127))", "(2, 'small')"],
    alters: ['MODIFY v TINYTEXT NULL'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, 'fresh')", "UPDATE {t} SET v = 'rewritten' WHERE id = 2"],
    path: 'in place',
  },
  {
    name: 'varbinary shrinks around values that fit',
    before: 'v VARBINARY(16) NULL',
    rows: ["(1, X'00112233')", "(2, X'01')"],
    alters: ['MODIFY v VARBINARY(4) NULL'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, X'AABB')", "UPDATE {t} SET v = X'CC' WHERE id = 2"],
    path: 'in place',
  },
  {
    name: 'enum drops a member no row holds',
    before: "v ENUM('alpha','beta','gamma') NULL",
    rows: ["(1, 'gamma')", "(2, 'alpha')", '(3, NULL)'],
    alters: ["MODIFY v ENUM('alpha','gamma') NULL"],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, 'gamma')", "UPDATE {t} SET v = 'gamma' WHERE id = 2"],
    // The order the declaration gives the members is part of the value.
    projection: 'id, v, v + 0',
    path: 'in place',
  },
  {
    name: 'two narrowings in one statement, one of them over a null',
    before: 'v BIGINT NULL, w VARCHAR(32) NULL',
    rows: ["(1, NULL, 'ab')", "(2, 4, 'cd')"],
    alters: ['MODIFY v SMALLINT NOT NULL, MODIFY w VARCHAR(4) NULL'],
    writes: ["INSERT INTO {t} (id, v, w) VALUES (90, 1, 'ef')", 'UPDATE {t} SET v = 5 WHERE id = 2'],
    projection: 'id, v, w',
    path: 'recopy',
  },
  {
    // Whichever statement the mirror reads first, the probe may already
    // show the second; the row written after it never fitted the first.
    name: 'varchar shrinks and widens again with a long row after',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'ab')", "(2, 'cd')"],
    alters: ['MODIFY v VARCHAR(8) NULL', 'MODIFY v VARCHAR(64) NULL'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, REPEAT('z', 40))", "UPDATE {t} SET v = REPEAT('y', 30) WHERE id = 2"],
  },
  // How the source is told to carry a change out - ALGORITHM, LOCK - is not
  // part of the change: each of these is taken exactly as it is without
  // the clause.
  {
    name: 'varchar widens beside ALGORITHM and LOCK',
    before: 'v VARCHAR(255) NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    alters: ['MODIFY v VARCHAR(2048) NULL,\r\n    ALGORITHM = INPLACE, LOCK = NONE'],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, REPEAT('x', 300))", "UPDATE {t} SET v = 'changed' WHERE id = 2"],
    path: 'not quarantined',
  },
  {
    name: 'not null relaxed beside ALGORITHM and LOCK',
    before: 'v BIGINT NOT NULL',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['MODIFY COLUMN v BIGINT NULL, ALGORITHM=INPLACE, LOCK=NONE'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, NULL)', 'UPDATE {t} SET v = NULL WHERE id = 2'],
    path: 'not quarantined',
  },
  {
    name: 'integer narrows around values that fit beside ALGORITHM',
    before: 'v BIGINT NULL',
    rows: ['(1, 32767)', '(2, -32768)'],
    alters: ['MODIFY v SMALLINT NULL, ALGORITHM=COPY'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 123)', 'UPDATE {t} SET v = 456 WHERE id = 2'],
    path: 'in place',
  },
  {
    name: 'enum gains a member beside ALGORITHM',
    before: "v ENUM('alpha','beta') NOT NULL",
    rows: ["(1, 'alpha')", "(2, 'beta')"],
    alters: ["MODIFY COLUMN v ENUM('alpha','beta','gamma') NOT NULL, ALGORITHM=INSTANT"],
    writes: ["INSERT INTO {t} (id, v) VALUES (90, 'gamma')", "UPDATE {t} SET v = 'gamma' WHERE id = 2"],
    path: 'not quarantined',
  },
  {
    name: 'column renamed beside ALGORITHM',
    before: 'v INT NULL',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['RENAME COLUMN v TO w, ALGORITHM=INSTANT'],
    writes: ['INSERT INTO {t} (id, w) VALUES (90, 9)', 'UPDATE {t} SET w = 8 WHERE id = 2'],
    path: 'not quarantined',
    projection: 'id, w',
  },
  {
    name: 'unique key added beside ALGORITHM and LOCK',
    before: 'v INT NULL',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['ADD UNIQUE KEY uq_v (v), ALGORITHM=INPLACE, LOCK=NONE'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  // An ORM changes a column and its index in one statement. A plain index
  // added beside a column is the column change; one dropped is not.
  {
    name: 'column dropped with its index',
    before: 'v INT NULL, w INT NULL, KEY ix_w (w)',
    rows: ['(1, 5, 50)', '(2, 6, 60)'],
    alters: ['DROP COLUMN w, DROP INDEX ix_w'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    // A dropped index may be the key rows are identified by, which the
    // statement does not say: the table is copied again.
    path: 'recopy',
  },
  {
    name: 'index renamed',
    before: 'v INT NULL, KEY ix_a (v)',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['RENAME INDEX ix_a TO ix_b'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  // Secondary indexes have nothing stored here: dropping one, or turning a
  // one-column index into a composite one, leaves the table in service.
  // The key rows are identified by is different: changing it recopies.
  {
    name: 'index dropped',
    before: 'v INT NULL, KEY ix_v (v)',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['DROP INDEX ix_v'],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  {
    name: 'one-column index made composite',
    before: 'v INT NULL, w INT NULL, KEY ix_v (v)',
    rows: ['(1, 5, 50)', '(2, 6, 60)'],
    alters: ['DROP INDEX ix_v, ADD INDEX ix_v (v, w), ALGORITHM=INPLACE, LOCK=NONE'],
    writes: ['INSERT INTO {t} (id, v, w) VALUES (90, 9, 90)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  {
    name: 'unique key made composite beside the primary key',
    before: 'v INT NULL, w INT NULL, UNIQUE KEY uq_v (v)',
    rows: ['(1, 5, 50)', '(2, 6, 60)'],
    alters: ['DROP INDEX uq_v, ADD UNIQUE KEY uq_v (v, w)'],
    writes: ['INSERT INTO {t} (id, v, w) VALUES (90, 5, 90)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  {
    name: 'primary key made composite',
    before: 'v INT NOT NULL',
    rows: ['(1, 5)', '(2, 6)'],
    alters: ['DROP PRIMARY KEY, ADD PRIMARY KEY (id, v)'],
    writes: ['INSERT INTO {t} (id, v) VALUES (1, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'recopy',
  },
  // What an application's own migrations do to a column most days: give it
  // a new name, a new default, a longer string, a NULL. None of these changes
  // a stored value, and each was once read as a reason to copy the table
  // again. Each one streams a row just before the statement, so the rows the
  // change finds are still in memory.
  {
    name: 'column renamed by CHANGE restating its definition',
    before: "v TINYINT(1) NOT NULL DEFAULT '0'",
    rows: ['(1, 1)', '(2, 0)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 1)'],
    alters: ["CHANGE v w TINYINT(1) NOT NULL DEFAULT '0'"],
    writes: ['INSERT INTO {t} (id, w) VALUES (90, 1)', 'UPDATE {t} SET w = 1 WHERE id = 2'],
    path: 'not quarantined',
    projection: 'id, w',
  },
  {
    name: 'column renamed by CHANGE on a schema-qualified table',
    before: 'v INT NOT NULL DEFAULT 3',
    rows: ['(1, 5)', '(2, 6)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 7)'],
    alters: ['ALTER TABLE {db}.{t} CHANGE COLUMN `v` `w` INT NOT NULL DEFAULT 3'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', 'UPDATE {t} SET w = 8 WHERE id = 2'],
    path: 'not quarantined',
    projection: 'id, w',
  },
  {
    name: 'column renamed by CHANGE and widened',
    before: 'v VARCHAR(16) NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'streamed')"],
    alters: ['CHANGE v w VARCHAR(64) NULL'],
    writes: ["INSERT INTO {t} (id, w) VALUES (90, REPEAT('x', 40))", "UPDATE {t} SET w = 'changed' WHERE id = 2"],
    path: 'not quarantined',
    projection: 'id, w',
  },
  {
    name: 'column renamed by CHANGE and narrowed around values that fit',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'fits')"],
    alters: ['CHANGE v w VARCHAR(8) NULL'],
    writes: ["INSERT INTO {t} (id, w) VALUES (90, 'newvalue')", "UPDATE {t} SET w = 'tiny' WHERE id = 2"],
    path: 'in place',
    projection: 'id, w',
  },
  {
    name: 'column renamed by CHANGE and narrowed around a value too long',
    before: 'v VARCHAR(64) NULL',
    rows: ["(1, 'abcdefghi')", "(2, 'de')"],
    alters: ['CHANGE v w VARCHAR(8) NULL'],
    writes: ["INSERT INTO {t} (id, w) VALUES (90, 'newvalue')", "UPDATE {t} SET w = 'tiny' WHERE id = 2"],
    path: 'recopy',
    projection: 'id, w',
  },
  {
    name: 'column renamed beside another redeclared',
    before: 'v INT NULL, w VARCHAR(10) NULL',
    rows: ["(1, 5, 'a')", "(2, 6, 'b')"],
    streamed: ["INSERT INTO {t} (id, v, w) VALUES (50, 7, 'c')"],
    alters: ['RENAME COLUMN v TO renamed, MODIFY w VARCHAR(40) NULL'],
    writes: ["INSERT INTO {t} (id, renamed, w) VALUES (90, 9, REPEAT('y', 30))", 'UPDATE {t} SET renamed = 8 WHERE id = 2'],
    path: 'not quarantined',
    projection: 'id, renamed, w',
  },
  {
    name: 'varchar widened and given a NULL default on a schema-qualified table',
    before: 'v VARCHAR(20) NOT NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'streamed')"],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = REPEAT('z', 45) WHERE id = 2"],
    path: 'not quarantined',
  },
  {
    name: 'varchar narrowed to a NULL default around values that fit',
    before: 'v VARCHAR(100) NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'streamed')"],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'changed' WHERE id = 2"],
    path: 'in place',
  },
  {
    name: 'char becomes varchar with a NULL default',
    before: 'v CHAR(10) NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'streamed')"],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'changed' WHERE id = 2"],
    path: 'not quarantined',
  },
  {
    name: 'text becomes varchar with a NULL default around values that fit',
    before: 'v TEXT NULL',
    rows: ["(1, 'abc')", "(2, 'de')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'streamed')"],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'changed' WHERE id = 2"],
    path: 'in place',
  },
  {
    name: 'enum becomes varchar with a NULL default',
    before: "v ENUM('pending','active','closed') NOT NULL DEFAULT 'pending'",
    rows: ["(1, 'active')", "(2, 'closed')"],
    streamed: ["INSERT INTO {t} (id, v) VALUES (50, 'pending')"],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'reopened' WHERE id = 2"],
  },
  {
    name: 'integer becomes varchar with a NULL default',
    before: 'v INT NOT NULL',
    rows: ['(1, 42)', '(2, -7)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 9)'],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'text now' WHERE id = 2"],
    // The stored integers become their text: copied again, by itself.
    path: 'recopy',
  },
  {
    name: 'boolean becomes varchar with a NULL default',
    before: "v TINYINT(1) NOT NULL DEFAULT '0'",
    rows: ['(1, 1)', '(2, 0)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 1)'],
    alters: ['ALTER TABLE {db}.{t} MODIFY COLUMN v varchar(50) DEFAULT NULL'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', "UPDATE {t} SET v = 'yes' WHERE id = 2"],
    path: 'recopy',
  },
  {
    name: 'default changed and comment added',
    before: 'v INT NULL DEFAULT 1',
    rows: ['(1, 5)', '(2, 6)'],
    streamed: ['INSERT INTO {t} (id, v) VALUES (50, 7)'],
    alters: ["MODIFY v INT NULL DEFAULT 2 COMMENT 'how many'", 'ALTER COLUMN v SET DEFAULT 4'],
    writes: ['INSERT INTO {t} (id) VALUES (90)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
  {
    name: 'an alter with no clause',
    before: 'v INT NULL',
    rows: ['(1, 5)', '(2, 6)'],
    alters: [''],
    writes: ['INSERT INTO {t} (id, v) VALUES (90, 9)', 'UPDATE {t} SET v = 8 WHERE id = 2'],
    path: 'not quarantined',
  },
]

/// What real deployments do to a mirrored table that one statement on a
/// quiet table does not show: several schema changes while the mirror is
/// down, so each is read against a table that has since moved on; an online
/// schema-change tool swapping a rebuilt table in under the old name; and a
/// change landing in the middle of a stream of writes.
type Scenario = {
  name: string
  /// Statements run before the mirror starts, `{t}` the table. The table
  /// keeps an `id` column that orders its rows, and row 1 is never written.
  setup: string[]
  /// Run with the mirror stopped, and read by it only once it is back.
  downtime?: boolean
  /// Statements the mirror reads while it streams, before a `downtime`
  /// run, and the columns it has to agree on before it stops.
  first?: { run: (table: string) => Promise<void>; columns: string }
  run: (table: string) => Promise<void>
  /// Compared columns.
  columns: string
  /// Whether the table is expected to be taken out of service and copied
  /// again. Unset, the path is recorded and not judged.
  recopies?: boolean
  /// The most quarantines the table may take over the whole run: a copy
  /// that keeps a stale description is quarantined again by the next
  /// statement.
  quarantinesAtMost?: number
}

function scenarioTable(index: number) {
  return `s_${String(index).padStart(2, '0')}`
}

const scenarios: Scenario[] = [
  {
    name: 'a text column added, widened and renamed while the mirror was down',
    setup: ['CREATE TABLE {t} (id INT PRIMARY KEY, v INT NULL) DEFAULT CHARACTER SET utf8mb4', 'INSERT INTO {t} VALUES (1, 10), (2, 20)'],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} ADD COLUMN note VARCHAR(20) NULL`)
      await sql(`INSERT INTO ${table} (id, v, note) VALUES (50, 5, 'first')`)
      await sql(`ALTER TABLE ${table} MODIFY note VARCHAR(64) NULL`)
      await sql(`ALTER TABLE ${table} RENAME COLUMN note TO remark`)
      await sql(`INSERT INTO ${table} (id, v, remark) VALUES (90, 9, 'second'), (91, 9, NULL)`)
      await sql(`UPDATE ${table} SET v = 21 WHERE id = 2`)
    },
    columns: 'id, v, remark',
    // The rename is read against a table that has moved on twice.
    recopies: true,
  },
  {
    name: 'a column added, dropped and added again under another type while the mirror was down',
    setup: ['CREATE TABLE {t} (id INT PRIMARY KEY, v INT NULL) DEFAULT CHARACTER SET utf8mb4', 'INSERT INTO {t} VALUES (1, 10), (2, 20)'],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} ADD COLUMN extra INT NULL`)
      await sql(`INSERT INTO ${table} (id, v, extra) VALUES (50, 5, 500)`)
      await sql(`ALTER TABLE ${table} DROP COLUMN extra`)
      await sql(`ALTER TABLE ${table} ADD COLUMN extra VARCHAR(10) NULL`)
      await sql(`INSERT INTO ${table} (id, v, extra) VALUES (90, 9, 'text')`)
      await sql(`UPDATE ${table} SET v = 21 WHERE id = 2`)
    },
    columns: 'id, v, extra',
    // Read while later statements are pending, the source no longer shows
    // the table the first one left, so the table is copied again; the
    // copy has to match all the same.
    recopies: true,
  },
  {
    // The first statement is read against a table that no longer has `b`,
    // so its text column is described from what the source still shows:
    // latin1, as the table is, not the utf8mb4 a bare declaration reads as.
    name: 'two columns added to a latin1 table and one dropped while the mirror was down',
    setup: ['CREATE TABLE {t} (id INT PRIMARY KEY, v INT NULL) DEFAULT CHARACTER SET latin1', 'INSERT INTO {t} VALUES (1, 10), (2, 20)'],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} ADD COLUMN a VARCHAR(10) NULL, ADD COLUMN b INT NULL`)
      await sql(`INSERT INTO ${table} (id, v, a, b) VALUES (50, 5, 'café', 1)`)
      await sql(`ALTER TABLE ${table} DROP COLUMN b`)
      await sql(`INSERT INTO ${table} (id, v, a) VALUES (90, 9, 'señor')`)
      await sql(`UPDATE ${table} SET v = 21 WHERE id = 2`)
    },
    columns: 'id, v, a',
    // Read while later statements are pending, the source no longer shows
    // the table the first one left, so the table is copied again; the
    // copy has to match all the same.
    recopies: true,
  },
  {
    // An online schema-change tool: build the new shape beside the table,
    // copy the rows, swap the names in one statement, drop the old one.
    name: 'a rebuilt copy swapped in under the table name',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, v INT NULL, KEY ix_v (v)) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 10), (2, 20), (3, 30)',
    ],
    run: async (table) => {
      await sql(`CREATE TABLE _${table}_new LIKE ${table}`)
      await sql(`ALTER TABLE _${table}_new ADD COLUMN extra INT NULL, ADD INDEX ix_extra (extra)`)
      await sql(`INSERT INTO _${table}_new (id, v) SELECT id, v FROM ${table}`)
      await sql(`INSERT INTO ${table} (id, v) VALUES (40, 4)`)
      await sql(`INSERT INTO _${table}_new (id, v) VALUES (40, 4)`)
      await sql(`RENAME TABLE ${table} TO _${table}_old, _${table}_new TO ${table}`)
      await sql(`DROP TABLE _${table}_old`)
      await sql(`INSERT INTO ${table} (id, v, extra) VALUES (90, 9, 900)`)
      await sql(`UPDATE ${table} SET v = 21, extra = 2 WHERE id = 2`)
    },
    columns: 'id, v, extra',
    recopies: false,
  },
  {
    // Schema changes land between the writes of a busy table with a
    // composite primary key and a unique key, not after them.
    name: 'columns added and widened in the middle of a stream of writes',
    setup: [
      'CREATE TABLE {t} (id INT NOT NULL, region INT NOT NULL, code VARCHAR(20) NULL, v INT NULL, ' +
        'PRIMARY KEY (id, region), UNIQUE KEY uq_code (code)) DEFAULT CHARACTER SET utf8mb4',
      "INSERT INTO {t} VALUES (1, 1, 'c1', 10), (2, 1, 'c2', 20), (3, 2, 'c3', 30)",
    ],
    run: async (table) => {
      let next = 100
      const burst = async (rows: number, columns: string, values: (id: number) => string) => {
        for (let written = 0; written < rows; written += 1) {
          next += 1
          await sql(`INSERT INTO ${table} (${columns}) VALUES (${values(next)})`)
          if (written % 5 === 0) await sql(`UPDATE ${table} SET v = v + 1 WHERE id = ${next - 1} AND region = 1`)
          if (written % 11 === 0) await sql(`DELETE FROM ${table} WHERE id = ${next - 3} AND region = 1`)
        }
      }
      await burst(60, 'id, region, code, v', (id) => `${id}, 1, 'c${id}', ${id}`)
      await sql(`ALTER TABLE ${table} ADD COLUMN extra INT NULL, ALGORITHM=INSTANT`)
      await burst(60, 'id, region, code, v, extra', (id) => `${id}, 1, 'c${id}', ${id}, ${id * 2}`)
      await sql(`ALTER TABLE ${table} MODIFY code VARCHAR(64) NULL`)
      await burst(60, 'id, region, code, v, extra', (id) => `${id}, 1, 'code-longer-than-twenty-${id}', ${id}, NULL`)
      await sql(`ALTER TABLE ${table} ADD COLUMN label VARCHAR(16) NULL AFTER code, ADD INDEX ix_v (v)`)
      await burst(60, 'id, region, code, label, v, extra', (id) => `${id}, 1, 'c${id}', 'l${id}', ${id}, 1`)
    },
    columns: 'id, region, code, label, v, extra',
    // Statements land between bursts of writes, so the mirror may read one
    // with the next already run; whether the table is copied again then
    // depends on timing, and only the rows are judged.
  },
  // Several column changes the mirror meets at once after a stop. The
  // probe then shows the table as the last of them left it, and each
  // earlier statement has to be read without taking that shape for its
  // own: the rows logged between the statements were written in the
  // order of the statement just before them.
  {
    name: 'a column renamed and moved by CHANGE, a row, then moved back, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a x INT NULL AFTER b`)
      await sql(`INSERT INTO ${table} (id, b, x) VALUES (50, 10, 20)`)
      await sql(`ALTER TABLE ${table} MODIFY x INT NULL AFTER id`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, x, b',
  },
  {
    name: 'a column moved by MODIFY, a row, then moved back, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} MODIFY a INT NULL AFTER b`)
      await sql(`INSERT INTO ${table} (id, b, a) VALUES (50, 10, 20)`)
      await sql(`ALTER TABLE ${table} MODIFY a INT NULL AFTER id`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, a, b',
  },
  {
    name: 'a column renamed by CHANGE, a row, then another column moved, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a x INT NULL`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (50, 20, 10)`)
      await sql(`ALTER TABLE ${table} MODIFY b INT NULL AFTER id`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, x, b',
  },
  {
    name: 'a column widened by MODIFY, a row, then another column moved, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} MODIFY a BIGINT NULL`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (50, 20, 10)`)
      await sql(`ALTER TABLE ${table} MODIFY b INT NULL AFTER id`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, a, b',
  },
  {
    name: 'a column renamed by RENAME COLUMN, a row, then another column moved, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} RENAME COLUMN a TO x`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (50, 20, 10)`)
      await sql(`ALTER TABLE ${table} MODIFY b INT NULL AFTER id`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, x, b',
  },
  {
    // The first statement rounds every stored value and the second widens
    // the column back; the source keeps the rounded values.
    name: 'a decimal renamed and narrowed by CHANGE, then widened back, while the mirror was down',
    setup: ['CREATE TABLE {t} (id INT PRIMARY KEY, a DECIMAL(10,2) NULL) DEFAULT CHARACTER SET utf8mb4', 'INSERT INTO {t} VALUES (1, 1.75), (2, 2.25)'],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a b DECIMAL(10,0) NULL`)
      await sql(`ALTER TABLE ${table} MODIFY b DECIMAL(10,2) NULL`)
      await sql(`INSERT INTO ${table} (id, b) VALUES (90, 9.99)`)
      await sql(`UPDATE ${table} SET b = 3.5 WHERE id = 2`)
    },
    columns: 'id, b',
  },
  {
    name: 'a decimal narrowed by MODIFY, then widened back, while the mirror was down',
    setup: ['CREATE TABLE {t} (id INT PRIMARY KEY, a DECIMAL(10,2) NULL) DEFAULT CHARACTER SET utf8mb4', 'INSERT INTO {t} VALUES (1, 1.75), (2, 2.25)'],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} MODIFY a DECIMAL(10,0) NULL`)
      await sql(`ALTER TABLE ${table} MODIFY a DECIMAL(10,2) NULL`)
      await sql(`INSERT INTO ${table} (id, a) VALUES (90, 9.99)`)
      await sql(`UPDATE ${table} SET a = 3.5 WHERE id = 2`)
    },
    columns: 'id, a',
  },
  {
    // The key a row is identified by is renamed: every later write, and
    // every later reopening of the table, has to find it under the new name.
    name: 'a primary key column renamed by CHANGE',
    setup: [
      'CREATE TABLE {t} (id INT NOT NULL, k INT NOT NULL, v INT NULL, PRIMARY KEY (k)) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 100, 1), (2, 200, 2)',
    ],
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE k order_key INT NOT NULL`)
      await sql(`INSERT INTO ${table} (id, order_key, v) VALUES (90, 900, 9)`)
      await sql(`UPDATE ${table} SET v = 21 WHERE order_key = 200`)
      await sql(`DELETE FROM ${table} WHERE order_key = 900`)
      await sql(`INSERT INTO ${table} (id, order_key, v) VALUES (91, 910, 10)`)
    },
    columns: 'id, order_key, v',
  },
  {
    name: 'a primary key column renamed by RENAME COLUMN',
    setup: [
      'CREATE TABLE {t} (id INT NOT NULL, k INT NOT NULL, v INT NULL, PRIMARY KEY (k)) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 100, 1), (2, 200, 2)',
    ],
    run: async (table) => {
      await sql(`ALTER TABLE ${table} RENAME COLUMN k TO order_key`)
      await sql(`INSERT INTO ${table} (id, order_key, v) VALUES (90, 900, 9)`)
      await sql(`UPDATE ${table} SET v = 21 WHERE order_key = 200`)
      await sql(`DELETE FROM ${table} WHERE order_key = 900`)
      await sql(`INSERT INTO ${table} (id, order_key, v) VALUES (91, 910, 10)`)
    },
    columns: 'id, order_key, v',
  },
  {
    name: 'two columns swap names in one RENAME COLUMN statement',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    run: async (table) => {
      await sql(`ALTER TABLE ${table} RENAME COLUMN a TO b, RENAME COLUMN b TO a`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET a = 21 WHERE id = 2`)
    },
    columns: 'id, a, b',
  },
  {
    name: 'two columns swap names in one CHANGE statement',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a b INT NULL, CHANGE b a INT NULL`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET a = 21 WHERE id = 2`)
    },
    columns: 'id, a, b',
  },
  {
    name: 'two columns renamed in one CHANGE statement',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a x INT NULL, CHANGE b y BIGINT NULL`)
      await sql(`INSERT INTO ${table} (id, x, y) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET x = 21 WHERE id = 2`)
    },
    columns: 'id, x, y',
  },
  {
    // The drop and the add leave the column count as it was, so a row logged
    // between the statements has as many values as the table has now.
    name: 'a column renamed by CHANGE, a row, then one column dropped and another added, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a VARCHAR(50) NULL, old_note INT NULL) DEFAULT CHARACTER SET utf8mb4',
      "INSERT INTO {t} VALUES (1, 'one', 11), (2, 'two', 22)",
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a b VARCHAR(50) NULL`)
      await sql(`INSERT INTO ${table} (id, b, old_note) VALUES (50, 'hello', 42)`)
      await sql(`ALTER TABLE ${table} DROP COLUMN old_note`)
      await sql(`ALTER TABLE ${table} ADD COLUMN new_count INT NULL`)
      await sql(`INSERT INTO ${table} (id, b, new_count) VALUES (90, 'later', 9)`)
      await sql(`UPDATE ${table} SET b = 'changed' WHERE id = 2`)
    },
    columns: 'id, b, new_count',
  },
  {
    name: 'a column widened by MODIFY, a row, then one column dropped and another added, while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a VARCHAR(50) NULL, old_note INT NULL) DEFAULT CHARACTER SET utf8mb4',
      "INSERT INTO {t} VALUES (1, 'one', 11), (2, 'two', 22)",
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} MODIFY a VARCHAR(80) NULL`)
      await sql(`INSERT INTO ${table} (id, a, old_note) VALUES (50, 'hello', 42)`)
      await sql(`ALTER TABLE ${table} DROP COLUMN old_note`)
      await sql(`ALTER TABLE ${table} ADD COLUMN new_count INT NULL`)
      await sql(`INSERT INTO ${table} (id, a, new_count) VALUES (90, 'later', 9)`)
      await sql(`UPDATE ${table} SET a = 'changed' WHERE id = 2`)
    },
    columns: 'id, a, new_count',
  },
  {
    // The dropped column's values stay in the files the table already
    // wrote; a column added later under the same name must not read them.
    name: 'a column dropped, then a rename by CHANGE and the column added back while the mirror was down',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, x VARCHAR(20) NULL) DEFAULT CHARACTER SET utf8mb4',
      "INSERT INTO {t} VALUES (1, 1, 'old-one'), (2, 2, 'old-two')",
    ],
    first: {
      run: async (table) => {
        await sql(`ALTER TABLE ${table} DROP COLUMN x`)
        await sql(`INSERT INTO ${table} (id, a) VALUES (40, 4)`)
      },
      columns: 'id, a',
    },
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a b INT NULL`)
      await sql(`ALTER TABLE ${table} ADD COLUMN x VARCHAR(20) NULL`)
      await sql(`INSERT INTO ${table} (id, b, x) VALUES (90, 9, 'new')`)
      await sql(`UPDATE ${table} SET b = 21 WHERE id = 2`)
    },
    columns: 'id, b, x',
  },
  {
    name: 'a rename the source undid before the mirror read it',
    setup: [
      'CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4',
      'INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)',
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} CHANGE a x INT NULL`)
      await sql(`INSERT INTO ${table} (id, x, b) VALUES (50, 20, 10)`)
      await sql(`ALTER TABLE ${table} CHANGE x a INT NULL`)
      await sql(`INSERT INTO ${table} (id, a, b) VALUES (90, 7, 8)`)
      await sql(`UPDATE ${table} SET a = 21 WHERE id = 2`)
    },
    columns: 'id, a, b',
  },
  {
    // VARCHAR keeps a value the ENUM never had; the ENUM again turns it
    // into the empty label.
    name: 'an enum made text and an enum again while the mirror was down',
    setup: [
      "CREATE TABLE {t} (id INT PRIMARY KEY, e ENUM('p','q','r') NULL) DEFAULT CHARACTER SET utf8mb4",
      "INSERT INTO {t} VALUES (1, 'p'), (2, 'q')",
    ],
    downtime: true,
    run: async (table) => {
      await sql(`ALTER TABLE ${table} MODIFY e VARCHAR(10) NULL`)
      await sql(`INSERT INTO ${table} (id, e) VALUES (50, 'other')`)
      await sql(`ALTER TABLE ${table} MODIFY e ENUM('p','q','r') NULL`)
      await sql(`INSERT INTO ${table} (id, e) VALUES (90, 'r')`)
      await sql(`UPDATE ${table} SET e = 'r' WHERE id = 2`)
    },
    columns: 'id, e, e + 0',
  },
  {
    name: "a column added with a default, a row, then one dropped and another added, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1, 2), (2, 3, 4)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD COLUMN c INT NOT NULL DEFAULT 0".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, b, c) VALUES (50, 1, 42, 7)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DROP COLUMN b".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN d INT NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, c, d",
  },
  {
    name: "a varchar widened, a row, then another column widened and one added, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a VARCHAR(20) NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'one', 1), (2, 'two', 2)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a VARCHAR(80) NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, b) VALUES (50, 'x', 42)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY b BIGINT NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN c INT NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET b = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, b, c",
  },
  {
    name: "a varchar widened, a column added, a row, then it dropped and another added, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a VARCHAR(20) NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'one'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a VARCHAR(80) NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN c INT NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, c) VALUES (50, 'x', 5)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DROP COLUMN c".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN d INT NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 'changed' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, d",
  },
  {
    name: "a column widened, a row, then an enum reordered, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, e ENUM('p','q') NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1, 'p'), (2, 2, 'q')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a BIGINT NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, e) VALUES (50, 5, 'p')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY e ENUM('z','p','q') NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, e, e + 0",
  },
  {
    name: "a column widened, a row, then a mediumint widened, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, m MEDIUMINT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1, -1), (2, 2, 2)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a BIGINT NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, m) VALUES (50, 5, -5)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY m INT NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, m",
  },
  {
    name: "a decimal narrowed with a bare DECIMAL, then widened back, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, d DECIMAL(10,2) NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1.75), (2, 2.25)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY d DECIMAL NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY d DECIMAL(10,2) NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET d = 3.5 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, d",
  },
  {
    name: "a set member dropped, then restored, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, s SET('a','b','c') NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'a,b'), (2, 'c')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY s SET('a','c') NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY s SET('a','b','c') NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET s = 'b' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, s",
  },
  {
    name: "a timestamp's fraction dropped, then restored, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, ts TIMESTAMP(6) NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, '2026-01-01 00:00:00.123456'), (2, '2026-01-02 00:00:00.5')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY ts TIMESTAMP(0) NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY ts TIMESTAMP(6) NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET ts = '2026-03-03 03:03:03.25' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, ts",
  },
  {
    name: "a character set narrowed, then restored, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c VARCHAR(20) CHARACTER SET utf8mb4 NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'café'), (2, 'plain')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY c VARCHAR(20) CHARACTER SET latin1 NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY c VARCHAR(20) CHARACTER SET utf8mb4 NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET c = 'naïve' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, c",
  },
  {
    name: "a datetime given fractions, a row, then the fractions dropped, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, t DATETIME NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, '2026-01-01 10:00:00'), (2, '2026-01-02 10:00:00')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY t DATETIME(6) NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, t) VALUES (50, '2026-01-01 10:00:00.700000')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY t DATETIME NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET t = '2026-05-05 05:05:05' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, t",
  },
  {
    name: "an enum reordered, a row, then reordered back, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, e ENUM('p','q','r') NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'p'), (2, 'q')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY e ENUM('p','r','q') NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, e) VALUES (50, 'q')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY e ENUM('p','q','r') NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET e = 'r' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, e, e + 0",
  },
  {
    name: "a column widened, a row, then a column added with a default, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 10), (2, 20)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a BIGINT NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a) VALUES (50, 100)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN tag VARCHAR(20) NULL DEFAULT 'init'".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, tag",
  },
  {
    name: "a column widened, a column added with a default, then its default changed, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 10), (2, 20)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a BIGINT NULL".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN s VARCHAR(8) NOT NULL DEFAULT 'new'".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ALTER COLUMN s SET DEFAULT 'old'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a) VALUES (90, 9)".replaceAll('{t}', table))
    },
    columns: "id, a, s",
  },
  {
    name: "an index added, then a column dropped and another added after the first, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL, c INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1, 2, 3), (2, 4, 5, 6)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD INDEX ix_a (a)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DROP COLUMN b".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN d INT NULL AFTER a".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, d, c) VALUES (90, 7, 8, 9)".replaceAll('{t}', table))
      await sql("UPDATE {t} SET d = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, d, c",
  },
  {
    name: "a rename with a conversion, then a column added back under a dropped name, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, x VARCHAR(20) NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1, 'old-one'), (2, 2, 'old-two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} DROP COLUMN x".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} RENAME COLUMN a TO b, CONVERT TO CHARACTER SET utf8mb4".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN x VARCHAR(20) NOT NULL DEFAULT 'fresh'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, b, x) VALUES (90, 9, 'new')".replaceAll('{t}', table))
    },
    columns: "id, b, x",
  },
  {
    name: "a generated column dropped and a column added after a change, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, v INT AS (a + 1) VIRTUAL, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} (id, a, b) VALUES (1, 1, 2), (2, 3, 4)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY a INT NULL COMMENT 'x'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, b) VALUES (50, 5, 6)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DROP COLUMN v".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ADD COLUMN c INT NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET a = 21 WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, a, b, c",
  },
  {
    name: "a table created again, written, truncated and written again while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1), (2, 2)"],
    downtime: true,
    run: async (table) => {
      await sql("DROP TABLE {t}".replaceAll('{t}', table))
      await sql("CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4".replaceAll('{t}', table))
      await sql("INSERT INTO {t} VALUES (1, 10), (2, 20)".replaceAll('{t}', table))
      await sql("TRUNCATE TABLE {t}".replaceAll('{t}', table))
      await sql("INSERT INTO {t} VALUES (1, 100), (3, 300)".replaceAll('{t}', table))
    },
    columns: "id, a",
  },
  {
    name: "a column dropped and added again under its name in one statement",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 999, 2), (2, 998, 3)"],
    run: async (table) => {
      await sql("ALTER TABLE {t} DROP COLUMN a, ADD COLUMN a INT NULL DEFAULT 7".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, b) VALUES (90, 9, 9)".replaceAll('{t}', table))
    },
    columns: "id, a, b",
  },
  {
    name: "a table converted, a row, then an enum reordered, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, e ENUM('p','q') NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'p'), (2, 'q')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, e) VALUES (50, 'p')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY e ENUM('z','p','q') NULL".replaceAll('{t}', table))
      await sql("UPDATE {t} SET e = 'z' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, e, e + 0",
  },
  {
    name: "a latin1 table converted to utf8mb4, then text written after the mirror restarted",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c VARCHAR(20) NULL) DEFAULT CHARACTER SET latin1", "INSERT INTO {t} VALUES (1, 'plain'), (2, 'two')"],
    first: {
      run: async (table) => {
        await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4".replaceAll('{t}', table))
      },
      columns: "id, c",
    },
    downtime: true,
    run: async (table) => {
      await sql("INSERT INTO {t} (id, c) VALUES (50, 'café')".replaceAll('{t}', table))
      await sql("UPDATE {t} SET c = 'naïve' WHERE id = 2".replaceAll('{t}', table))
    },
    columns: "id, c",
    recopies: false,
  },
  {
    name: "a text column redeclared, a row, then the table default changed and the column redeclared again, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c TEXT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'plain'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY c TEXT NULL COMMENT 'step1'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, c) VALUES (50, 'café')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DEFAULT CHARACTER SET latin1".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY c TEXT NULL".replaceAll('{t}', table))
    },
    columns: "id, c",
  },
  {
    name: "a column added with an expression default, then its default dropped, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1), (2, 2)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD COLUMN token VARCHAR(36) NOT NULL DEFAULT (CONCAT('t', 'x'))".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ALTER COLUMN token DROP DEFAULT".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, token) VALUES (90, 9, 'given')".replaceAll('{t}', table))
    },
    columns: "id, a, token",
  },
  {
    name: "a bit column added with a default, then its default changed, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1), (2, 2)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD COLUMN flag BIT(1) NOT NULL DEFAULT b'0'".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} ALTER COLUMN flag SET DEFAULT b'1'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a) VALUES (90, 9)".replaceAll('{t}', table))
    },
    columns: "id, a, flag + 0",
  },
  {
    name: "a table converted to another collation, then an index added after the mirror restarted",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c VARCHAR(20) NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'plain'), (2, 'two')"],
    first: {
      run: async (table) => {
        await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin".replaceAll('{t}', table))
      },
      columns: "id, c",
    },
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD INDEX ix_c (c)".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, c) VALUES (50, 'Café')".replaceAll('{t}', table))
    },
    columns: "id, c",
    recopies: false,
  },
  {
    name: "a latin1 text column converted, a long row, then made TEXT again, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c TEXT NULL) DEFAULT CHARACTER SET latin1", "INSERT INTO {t} VALUES (1, 'plain'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, c) VALUES (50, REPEAT('x', 100000))".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY c TEXT NULL".replaceAll('{t}', table))
    },
    columns: "id, LENGTH(c)",
  },
  {
    name: "a utf8mb4 column of a latin1 table redeclared, then the table converted, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c VARCHAR(20) CHARACTER SET utf8mb4 NULL) DEFAULT CHARACTER SET latin1", "INSERT INTO {t} VALUES (1, 'őr'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY c VARCHAR(20) NULL".replaceAll('{t}', table))
      // Text whose latin1 bytes are also valid UTF-8, so a wrong reading
      // stores the wrong text instead of failing to decode.
      await sql("INSERT INTO {t} (id, c) VALUES (50, 'Ã©')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4".replaceAll('{t}', table))
    },
    columns: "id, c, HEX(c)",
  },
  {
    name: "a generated expression changed, then an index added after the mirror restarted",
    quarantinesAtMost: 1,
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, g INT AS (a * 2) STORED) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} (id, a) VALUES (1, 1), (2, 2)"],
    first: {
      run: async (table) => {
        await sql("ALTER TABLE {t} MODIFY g INT AS (a * 3) STORED".replaceAll('{t}', table))
      },
      columns: "id, a, g",
    },
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD INDEX ix_a (a)".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a) VALUES (50, 5)".replaceAll('{t}', table))
    },
    columns: "id, a, g",
  },
  {
    name: "two columns swap names again while the mirror was down, a row, then one moved back",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL, b INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 10, 20), (2, 11, 21)"],
    first: {
      run: async (table) => {
        await sql("ALTER TABLE {t} RENAME COLUMN a TO b, RENAME COLUMN b TO a".replaceAll('{t}', table))
      },
      columns: "id, a, b",
    },
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} RENAME COLUMN a TO b, RENAME COLUMN b TO a".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a, b) VALUES (50, 100, 200)".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY a INT NULL AFTER b".replaceAll('{t}', table))
    },
    columns: "id, a, b",
  },
  {
    name: "a latin1 column of a utf8mb4 table redeclared, a row, then the default and the column changed back, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c TEXT CHARACTER SET latin1 NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 'plain'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} MODIFY c TEXT NULL".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, c) VALUES (50, 'café')".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} DEFAULT CHARACTER SET latin1".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY c TEXT NULL".replaceAll('{t}', table))
    },
    columns: "id, c, HEX(c)",
  },
  {
    name: "a latin1 tinytext converted, a long row, then made tinytext again, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, c TINYTEXT NULL) DEFAULT CHARACTER SET latin1", "INSERT INTO {t} VALUES (1, 'ok'), (2, 'two')"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} CONVERT TO CHARACTER SET utf8mb4".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, c) VALUES (50, REPEAT('a', 300))".replaceAll('{t}', table))
      await sql("ALTER TABLE {t} MODIFY c TINYTEXT NULL".replaceAll('{t}', table))
    },
    columns: "id, LENGTH(c)",
  },
  {
    name: "a column added with an expression default, then given its text as a literal default, while the mirror was down",
    setup: ["CREATE TABLE {t} (id INT PRIMARY KEY, a INT NULL) DEFAULT CHARACTER SET utf8mb4", "INSERT INTO {t} VALUES (1, 1), (2, 2)"],
    downtime: true,
    run: async (table) => {
      await sql("ALTER TABLE {t} ADD COLUMN token VARCHAR(40) NOT NULL DEFAULT (CONCAT('t', 'x'))".replaceAll('{t}', table))
      // The expression's own text, quotes and all, as a string literal.
      await sql("ALTER TABLE {t} ALTER COLUMN token SET DEFAULT 'concat(''t'',''x'')'".replaceAll('{t}', table))
      await sql("INSERT INTO {t} (id, a) VALUES (90, 9)".replaceAll('{t}', table))
    },
    columns: "id, a, token",
  },
]


/// Random migrations: a seeded sequence of two to four column changes with
/// rows written, changed and deleted between them, compared with the source
/// afterwards. The listed scenarios are the shapes someone thought of; these
/// are the ones nobody did.
///
/// Half of them run while the mirror is down, so every statement is pending
/// when the first is read; only the rows are judged there. The other half
/// run on a live mirror that has read each statement before the next one
/// runs. There a statement the mirror can take in place has to be taken in
/// place: a mirror that copied every table again would match the source
/// too, and pass a check of rows alone.
///
/// `PINTAIL_MIGRATIONS_GENERATED` sets how many (0 turns them off) and
/// `PINTAIL_MIGRATIONS_SEED` the seed, which every case's name carries.
const GENERATED = Number(process.env.PINTAIL_MIGRATIONS_GENERATED ?? 24)
const GENERATED_SEED = Number(process.env.PINTAIL_MIGRATIONS_SEED ?? 1222)

type Kind =
  | 'int'
  | 'bigint'
  | 'uint'
  | 'mediumint'
  | 'varchar20'
  | 'varchar40'
  | 'decimal2'
  | 'decimal0'
  | 'enum'
  | 'enumr'
  | 'set'
  | 'dt0'
  | 'dt6'
  | 'ts0'
const DECLARE: Record<Kind, string> = {
  int: 'INT NULL',
  bigint: 'BIGINT NULL',
  uint: 'INT UNSIGNED NULL',
  mediumint: 'MEDIUMINT NULL',
  varchar20: 'VARCHAR(20) NULL',
  varchar40: 'VARCHAR(40) NULL',
  decimal2: 'DECIMAL(10,2) NULL',
  decimal0: 'DECIMAL(10,0) NULL',
  enum: "ENUM('p','q','r') NULL",
  enumr: "ENUM('r','q','p') NULL",
  set: "SET('a','b','c') NULL",
  dt0: 'DATETIME NULL',
  dt6: 'DATETIME(6) NULL',
  ts0: 'TIMESTAMP NULL',
}
/// The declarations a column may move to: within its family, so the rows
/// written before and after both fit.
const NEXT: Record<Kind, Kind[]> = {
  int: ['bigint', 'mediumint'],
  bigint: ['int'],
  uint: ['bigint'],
  mediumint: ['int'],
  varchar20: ['varchar40'],
  varchar40: ['varchar20'],
  decimal2: ['decimal0'],
  decimal0: ['decimal2'],
  enum: ['enumr', 'varchar20'],
  enumr: ['enum'],
  set: ['varchar40'],
  dt0: ['dt6'],
  dt6: ['dt0'],
  ts0: ['dt0'],
}
/// Changes a caught-up mirror may answer with a copy rather than in place:
/// the source rewrote stored values (a scale or fraction dropped, a value
/// that no longer fits), or the change reads more than this declaration
/// (a TIMESTAMP made a DATETIME).
const MAY_RECOPY = new Set([
  'decimal2>decimal0',
  'dt6>dt0',
  'ts0>dt0',
  'int>mediumint',
  'bigint>int',
  'varchar40>varchar20',
  'uint>bigint',
  'set>varchar40',
  // A DECIMAL's scale is how its values are stored.
  'decimal0>decimal2',
])

/// A 32-bit mix of the seed and the case number, so neighbouring cases
/// draw unrelated sequences.
function mixed(seed: number, index: number) {
  let state = (Math.imul(seed ^ 0x9e3779b9, 0x85ebca6b) ^ Math.imul(index + 1, 0xc2b2ae35)) >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let value = state
    value = Math.imul(value ^ (value >>> 15), value | 1)
    value ^= value + Math.imul(value ^ (value >>> 7), value | 61)
    return ((value ^ (value >>> 14)) >>> 0) / 2 ** 32
  }
}

function literal(kind: Kind, next: () => number, id: number): string {
  switch (kind) {
    case 'int':
    case 'bigint':
    case 'mediumint':
      return String(Math.floor(next() * 2000) - 1000)
    case 'uint':
      return String(Math.floor(next() * 2000))
    case 'varchar20':
    case 'varchar40':
      return `'v${id}-${Math.floor(next() * 1000)}'`
    case 'decimal2':
    case 'decimal0':
      return (next() * 100).toFixed(2)
    case 'enum':
    case 'enumr':
      return `'${['p', 'q', 'r'][Math.floor(next() * 3)]}'`
    case 'set':
      return `'${['a', 'b', 'a,c', 'b,c'][Math.floor(next() * 4)]}'`
    case 'dt0':
    case 'dt6':
    case 'ts0':
      return `'2026-0${1 + Math.floor(next() * 9)}-1${Math.floor(next() * 9)} 10:00:0${Math.floor(next() * 9)}.${String(Math.floor(next() * 999999)).padStart(6, '0')}'`
  }
}

function generatedScenario(index: number): Scenario {
  const next = mixed(GENERATED_SEED, index)
  const pick = <T>(items: T[]): T => items[Math.floor(next() * items.length)]
  const live = index % 2 === 1
  const kinds = Object.keys(DECLARE) as Kind[]
  let columns: Array<{ name: string; kind: Kind; indexed?: boolean }> = ['a', 'b', 'c'].map((name) => ({
    name,
    kind: pick(kinds),
  }))
  const initial = columns.map((column) => ({ ...column }))
  // Names the table has had, so a later one may come back to an old name.
  const gone: string[] = []
  let fresh = 0
  let row = 100
  let mayRecopy = false
  // Each step: the statements of one change, and the columns the table has
  // once it is done.
  const steps: Array<{ statements: string[]; columns: string }> = []
  const shape = () => ['id', ...columns.map((column) => column.name)].join(', ')
  const writes = (): string[] => {
    const statements: string[] = []
    row += 1
    statements.push(
      `INSERT INTO {t} (id, ${columns.map((column) => column.name).join(', ')}) ` +
        `VALUES (${row}, ${columns.map((column) => literal(column.kind, next, row)).join(', ')})`,
    )
    const changed = pick(columns)
    if (next() < 0.5) statements.push(`UPDATE {t} SET ${changed.name} = ${literal(changed.kind, next, row)} WHERE id = 2`)
    if (next() < 0.2) statements.push(`DELETE FROM {t} WHERE id = ${row - 1}`)
    return statements
  }
  const position = (moved?: { name: string }) => {
    const others = columns.filter((column) => column !== moved)
    const roll = next()
    if (roll < 0.15) return ' FIRST'
    if (roll < 0.3 && others.length > 0) return ` AFTER ${pick(others).name}`
    return ''
  }
  let charset = 'utf8mb4'
  // Once the table default has moved, a text column declared or converted
  // after it changes character set, which a copy answers.
  let charsetMoved = false
  const text = (kind: Kind) => ['varchar20', 'varchar40', 'enum', 'enumr', 'set'].includes(kind)
  const newName = () => {
    fresh += 1
    // An old name now and then: one a column had before it was dropped or
    // renamed away.
    return gone.length > 0 && next() < 0.3
      ? gone.splice(Math.floor(next() * gone.length), 1)[0]
      : `n${fresh}`
  }
  // One clause, applied to the model of the table.
  const clause = (): string | undefined => {
    const choice = Math.floor(next() * 9)
    const target = pick(columns)
    if (charsetMoved && text(target.kind) && [2, 3, 7].includes(choice)) mayRecopy = true
    if (choice === 0) {
      const column = { name: newName(), kind: pick(kinds) }
      if (charsetMoved && text(column.kind)) mayRecopy = true
      const withDefault = column.kind === 'int' && next() < 0.5 ? ' DEFAULT 7' : ''
      columns.push(column)
      return `ADD COLUMN ${column.name} ${DECLARE[column.kind]}${withDefault}${position(column)}`
    }
    if (choice === 1 && columns.length > 1) {
      columns = columns.filter((column) => column !== target)
      gone.push(target.name)
      return `DROP COLUMN ${target.name}`
    }
    if (choice === 2 || choice === 7) {
      const from = target.kind
      target.kind = pick(NEXT[target.kind])
      if (MAY_RECOPY.has(`${from}>${target.kind}`)) mayRecopy = true
      return `MODIFY ${target.name} ${DECLARE[target.kind]}${choice === 2 ? position(target) : ''}`
    }
    if (choice === 3 || choice === 4) {
      const name = newName()
      if (target.indexed) mayRecopy = true
      gone.push(target.name)
      const from = target.name
      target.name = name
      return choice === 3
        ? `CHANGE ${from} ${name} ${DECLARE[target.kind]}`
        : `RENAME COLUMN ${from} TO ${name}`
    }
    if (choice === 5) {
      target.indexed = true
      fresh += 1
      return `ADD INDEX ix_${fresh} (${target.name})`
    }
    if (choice === 6 && columns.length > 1 && next() < 0.5) {
      // Two columns swap names; their declarations stay where they were.
      const [first, second] = [columns[0]!, columns[1]!]
      ;[first.name, second.name] = [second.name, first.name]
      ;[first.indexed, second.indexed] = [second.indexed, first.indexed]
      if (first.indexed || second.indexed) mayRecopy = true
      return `RENAME COLUMN ${second.name} TO ${first.name}, RENAME COLUMN ${first.name} TO ${second.name}`
    }
    if (choice === 6) {
      // The table's default changes; a text column redeclared after it
      // takes the new one.
      charset = charset === 'utf8mb4' ? 'latin1' : 'utf8mb4'
      charsetMoved = true
      return `DEFAULT CHARACTER SET ${charset}`
    }
    if (charsetMoved) mayRecopy = true
    charset = 'utf8mb4'
    return 'CONVERT TO CHARACTER SET utf8mb4'
  }
  const changes = 2 + Math.floor(next() * 3)
  for (let change = 0; change < changes; change += 1) {
    // Now and then two clauses in one statement: a name the first frees is
    // then not taken by the second, which the source would refuse.
    const clauses = [clause()]
    if (next() < 0.25 && /^(ADD COLUMN|DROP|MODIFY|CHANGE|RENAME COLUMN|ADD INDEX)/.test(clauses[0]!) && !clauses[0]!.includes(', ')) {
      // A second clause that adds a column under a fresh name: the source
      // resolves a clause's column names against the table as it was
      // before the statement, so a second clause naming a column the
      // first one renamed or added would be refused.
      fresh += 1
      const column = { name: `n${fresh}`, kind: pick(kinds) }
      if (charsetMoved && text(column.kind)) mayRecopy = true
      columns.push(column)
      clauses.push(`ADD COLUMN ${column.name} ${DECLARE[column.kind]}`)
    }
    // Two kinds of column change in one statement are copied again by
    // design, and MariaDB's catalogue spells defaults in a form an added
    // column's fill does not read.
    if (clauses.length > 1 || (FLAVOR === 'mariadb' && clauses.some((text) => text!.startsWith('ADD COLUMN')))) {
      mayRecopy = true
    }
    const statement = `ALTER TABLE {t} ${clauses.filter(Boolean).join(', ')}`
    // Live, a row follows every statement: the mirror is waited for by its
    // rows, and a statement no row shows would not be waited for at all.
    steps.push({ statements: [statement, ...(live || next() < 0.8 ? writes() : [])], columns: shape() })
  }
  steps.push({ statements: writes(), columns: shape() })
  const seedRows = [1, 2].map((id) => `(${id}, ${initial.map((column) => literal(column.kind, next, id)).join(', ')})`)
  const alters = steps
    .flatMap((step) => step.statements)
    .filter((statement) => statement.startsWith('ALTER'))
    .map((statement) => statement.replace('ALTER TABLE {t} ', ''))
  return {
    name:
      `generated ${live ? 'live' : 'pending'} migration ${GENERATED_SEED}/${index}: ` +
      `${alters.join('; ')}`,
    setup: [
      `CREATE TABLE {t} (id INT PRIMARY KEY, ${initial.map((column) => `${column.name} ${DECLARE[column.kind]}`).join(', ')}) ` +
        'DEFAULT CHARACTER SET utf8mb4',
      `INSERT INTO {t} (id, ${initial.map((column) => column.name).join(', ')}) VALUES ${seedRows.join(', ')}`,
    ],
    downtime: !live,
    run: async (table) => {
      for (const step of steps) {
        for (const statement of step.statements) await sql(statement.replaceAll('{t}', table))
        // Live: the mirror reads each change before the next one runs.
        if (live) await converge(table, step.columns)
      }
    },
    columns: shape(),
    recopies: live && !mayRecopy ? false : undefined,
  }
}

for (let index = 0; index < GENERATED; index += 1) scenarios.push(generatedScenario(index))

function narrowedTable(index: number) {
  return `n_${String(index).padStart(2, '0')}`
}

function addedTable(index: number) {
  return `a_${String(index).padStart(2, '0')}`
}

/// Everything the replica printed, so a check can ask what it decided.
const pintailOutput: string[] = []

function relay(stream: ReadableStream<Uint8Array>, sink: NodeJS.WriteStream) {
  void (async () => {
    const decoder = new TextDecoder()
    for await (const chunk of stream) {
      sink.write(chunk)
      pintailOutput.push(decoder.decode(chunk, { stream: true }))
    }
  })()
}

type Check = { table: string; family: string; check: string; status: 'PASS' | 'FAIL'; detail?: string }
const results: Check[] = []
const started = Date.now()

function log(message: string) {
  console.log(`[migrations +${((Date.now() - started) / 1000).toFixed(1)}s] ${message}`)
}

function record(table: string, family: string, check: string, status: Check['status'], detail?: string) {
  results.push({ table, family, check, status, detail })
  // A failure's whole difference goes to the log: the first line of it says
  // which row disagreed and nothing about how.
  log(`${status}  ${table} · ${check}`)
  if (detail) console.log(detail.split('\n').map((line) => `    ${line}`).join('\n'))
}

let mysqlConnection: mysql.Connection | undefined
let pintailWire: mysql.Connection | undefined
let pintailProcess: ReturnType<typeof Bun.spawn> | undefined
let pintailBinary = ''
let pintailDataDir = ''
let pintailHttpPort = 0
let pintailWirePort = 0
let pintailUrl = ''
let token = ''
let wireSecret = ''
let databaseId = ''
let mysqlStarted = false

async function sql(statement: string) {
  await mysqlConnection!.query(statement)
}

async function mysqlRows(statement: string): Promise<unknown[][]> {
  const [rows] = await mysqlConnection!.query<mysql.RowDataPacket[]>({
    sql: statement,
    rowsAsArray: true,
  })
  return rows as unknown as unknown[][]
}

async function api<T>(path: string, options: { method?: string; body?: unknown; auth?: boolean } = {}): Promise<T> {
  const response = await fetch(`${pintailUrl}${path}`, {
    method: options.method ?? 'GET',
    headers: {
      ...(options.auth === false ? {} : { Authorization: `Bearer ${token}` }),
      ...(options.body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: options.body === undefined ? undefined : JSON.stringify(options.body),
  })
  const text = await response.text()
  if (!response.ok) throw new Error(`${options.method ?? 'GET'} ${path} returned ${response.status}: ${text}`)
  return text ? (JSON.parse(text) as T) : (undefined as T)
}

async function pintailQuery(statement: string): Promise<unknown[][]> {
  for (let attempt = 0; ; attempt += 1) {
    if (!pintailWire) {
      pintailWire = await mysql.createConnection({
        host: '127.0.0.1',
        port: pintailWirePort,
        user: DATABASE,
        password: wireSecret,
        database: DATABASE,
        supportBigNumbers: true,
        bigNumberStrings: true,
        dateStrings: true,
        typeCast: (field, next) =>
          field.type === 'VAR_STRING' || field.type === 'STRING' || field.type === 'BLOB'
            ? field.buffer()
            : next(),
      })
    }
    const connection = pintailWire
    try {
      const [rows] = await connection.query<mysql.RowDataPacket[]>({ sql: statement, rowsAsArray: true })
      return rows as unknown as unknown[][]
    } catch (error) {
      if (/still being copied/.test(String(error)) && attempt < 360) {
        await Bun.sleep(500)
        continue
      }
      if (/ECONNREFUSED|ECONNRESET|EPIPE|closed state|Connection lost/i.test(String(error))) {
        pintailWire = undefined
        try {
          await connection.end()
        } catch {}
        if (attempt < 4) {
          await Bun.sleep(1000)
          continue
        }
      }
      throw error
    }
  }
}

/// The source's value with only the driver's representation normalised.
///
/// Two representations move under a migration without the value moving with
/// them, and both would otherwise read as a rewrite: a BLOB arrives as a
/// Buffer where the TEXT it was arrives as a string, and a BIGINT arrives as a
/// string where the INT it was arrives as a number. What must NOT be
/// normalised is precision - the shared canonical form rounds to four
/// decimals, which hides exactly the rewrites this measures.
function sourceValue(value: unknown): string {
  if (value === null || value === undefined) return 'NULL'
  if (Buffer.isBuffer(value)) {
    const text = value.toString('utf8')
    return Buffer.compare(Buffer.from(text, 'utf8'), value) === 0
      ? text
      : `0x${value.toString('hex')}`
  }
  return String(value)
}

async function sourceRow(statement: string): Promise<string> {
  return ((await mysqlRows(statement))[0] ?? []).map(sourceValue).join('|')
}

/// A log position ordered within one server's log: a log's number outgrows
/// its zero padding, and only the longer name is then the later one.
type LogPosition = [number, string, number]

function laterOrSame(left: LogPosition, right: LogPosition): boolean {
  for (const index of [0, 1, 2] as const) {
    if (left[index] !== right[index]) return left[index] > right[index]
  }
  return true
}

/// The end of the source's log now.
async function sourceLogEnd(): Promise<LogPosition | undefined> {
  for (const statement of ['SHOW BINARY LOG STATUS', 'SHOW MASTER STATUS']) {
    try {
      const [row] = await mysqlRows(statement)
      if (row) return [String(row[0]).length, String(row[0]), Number(row[1])]
    } catch {
      // The other spelling.
    }
  }
  return undefined
}

/// Where the mirror's stream has durably read to, from its own metadata.
function streamPosition(): LogPosition | undefined {
  const meta = new Database(join(pintailDataDir, 'pintail-meta.db'), { readonly: true })
  try {
    const row = meta
      .query('SELECT binlog_file, binlog_pos FROM checkpoints WHERE db_id = ?1')
      .get(databaseId) as { binlog_file: string | null; binlog_pos: number | null } | null
    if (!row?.binlog_file || row.binlog_pos === null) return undefined
    return [row.binlog_file.length, row.binlog_file, row.binlog_pos]
  } catch {
    return undefined
  } finally {
    meta.close()
  }
}

/// A table's standing in the metadata store, and the queue of automatic
/// copies as one text: the tables set aside and the ones being copied. The
/// queue moved when that text changed.
function copyStanding(table: string): { waiting: boolean; reason: string | null; queue: string; entries: { name: string; copying: boolean; reason: string | null }[] } | undefined {
  const meta = new Database(join(pintailDataDir, 'pintail-meta.db'), { readonly: true })
  try {
    const rows = meta
      .query('SELECT name, state, last_error FROM tables WHERE db_id = ?1 AND orphaned_at IS NULL ORDER BY name')
      .all(databaseId) as { name: string; state: string; last_error: string | null }[]
    const waits = (state: string) => state === 'needs_resync' || state === 'snapshotting'
    const own = rows.find((row) => row.name.toLowerCase() === table.toLowerCase())
    return {
      waiting: !!own && waits(own.state),
      reason: own?.last_error ?? null,
      queue: rows.filter((row) => waits(row.state)).map((row) => `${row.name}:${row.state}`).join(','),
      // Who waits, and why. The reason is cleared when a copy begins: a table
      // being copied stands for the one it was set aside for (`converge`).
      entries: rows.filter((row) => waits(row.state)).map((row) => ({ name: row.name, copying: row.state === 'snapshotting', reason: row.last_error })),
    }
  } catch {
    return undefined
  } finally {
    meta.close()
  }
}

/// Compares one table against the source until they agree, and returns the
/// surviving difference. The window counts from the moment the stream has
/// read past everything the source held when the check began: before that,
/// the check waits as long as the stream keeps moving, so a slow host is no
/// failure, and fails once it has stood still for a window, so a stopped
/// stream is one. A table set aside for an automatic copy waits as long as
/// the queue of copies moves, and its window counts from the end of its own
/// copy; it fails when the queue stands still for a window, when a
/// table comes back into it for the same reason while this one waits (the
/// queue then moves without coming nearer), or when the table is set aside
/// again for the same reason after its copy. Whatever moves, it fails after
/// `WAIT_LIMIT_MS`.
async function converge(table: string, columns: string, deadlineMs = CONVERGE_MS): Promise<string | undefined> {
  const statement = `SELECT ${columns} FROM ${table} ORDER BY id`
  const target = await sourceLogEnd()
  let passedAt: number | undefined = target ? undefined : Date.now()
  const startedAt = Date.now()
  let seen = streamPosition()
  let movedAt = startedAt
  let last: string | undefined = 'never compared'
  let waited: { reason: string | null; queue: string; movedAt: number; inside: Map<string, string>; begun: Set<string> } | undefined
  let copied: { reason: string | null } | undefined
  for (;;) {
    const expected = await mysqlRows(statement)
    try {
      last = diffRows(expected, await pintailQuery(statement))
      if (last === undefined) return undefined
    } catch (error) {
      last = String(error)
    }
    const now = Date.now()
    const position = streamPosition()
    if (position && (!seen || !laterOrSame(seen, position))) {
      seen = position
      movedAt = now
    }
    if (passedAt === undefined && position && target && laterOrSame(position, target)) passedAt = now
    if (now > startedAt + WAIT_LIMIT_MS) return `${last} (still waiting after ${WAIT_LIMIT_MS / 1000} s, whatever moved)`
    const standing = copyStanding(table)
    if (standing?.waiting) {
      if (copied?.reason && standing.reason === copied.reason) {
        return `${last} (set aside again after its copy, for the same reason: ${standing.reason})`
      }
      waited ??= { reason: null, queue: standing.queue, movedAt: now, inside: new Map(), begun: new Set() }
      waited.reason = standing.reason ?? waited.reason
      // Set aside, copied, and set aside again for the same reason: a table
      // that has begun its copy, or left the queue, must not be back in it.
      const told = (name: string, reason: string) => `${name}: ${reason}`
      const inside = new Map<string, string>()
      for (const { name, copying, reason: given } of standing.entries) {
        const reason = given ?? waited.inside.get(name)
        if (!reason) continue
        if (!copying && waited.begun.has(told(name, reason))) {
          return `${last} (waits for its copy while a table goes round: ${told(name, reason)})`
        }
        inside.set(name, reason)
        if (copying) waited.begun.add(told(name, reason))
      }
      for (const [name, reason] of waited.inside) if (inside.get(name) !== reason) waited.begun.add(told(name, reason))
      waited.inside = inside
      if (waited.queue !== standing.queue) {
        waited.queue = standing.queue
        waited.movedAt = now
      }
      if (now > waited.movedAt + deadlineMs) {
        return `${last} (waits for its copy, and the queue of copies stood still: ${standing.queue})`
      }
      await Bun.sleep(1000)
      continue
    }
    if (waited) {
      // Its own copy has ended: the window starts again from here.
      copied = { reason: waited.reason }
      waited = undefined
      passedAt = now
    }
    if (passedAt !== undefined && now > passedAt + deadlineMs) return last
    if (passedAt === undefined && now > movedAt + deadlineMs) {
      return `${last} (the stream stood still at ${seen?.[1]}:${seen?.[2]} before ${target?.[1]}:${target?.[2]})`
    }
    await Bun.sleep(1000)
  }
}

/// The rows the migration did not write to, compared on their own: a mirror
/// that only replays post-migration events passes every other check here and
/// fails this one.
async function compareUntouched(table: string, columns: string, ids: number[]): Promise<string | undefined> {
  const statement = `SELECT ${columns} FROM ${table} WHERE id IN (${ids.join(',')}) ORDER BY id`
  const expected = await mysqlRows(statement)
  // A replica that lost a column refuses the query; that is this check
  // failing, not the gate.
  try {
    return diffRows(expected, await pintailQuery(statement))
  } catch (error) {
    return String(error)
  }
}

async function startPintail() {
  pintailWire = undefined
  pintailProcess = Bun.spawn(
    [pintailBinary, '--data-dir', pintailDataDir, '--http-bind', `127.0.0.1:${pintailHttpPort}`, '--wire-bind', `127.0.0.1:${pintailWirePort}`],
    {
      cwd: repository,
      stdout: 'pipe',
      stderr: 'pipe',
      env: { ...process.env, PINTAIL_SUPERVISOR_INTERVAL_MS: SUPERVISOR_MS, _RJEM_MALLOC_CONF: 'dirty_decay_ms:0,muzzy_decay_ms:0' },
    },
  )
  relay(pintailProcess.stdout as ReadableStream<Uint8Array>, process.stdout)
  relay(pintailProcess.stderr as ReadableStream<Uint8Array>, process.stderr)
  for (let attempt = 0; attempt < 240; attempt += 1) {
    try {
      if ((await fetch(`${pintailUrl}/health`)).ok) return
    } catch {}
    await Bun.sleep(500)
  }
  throw new Error('pintail did not become healthy within 120 seconds')
}

async function stopPintail() {
  if (!pintailProcess) return
  try {
    await pintailWire?.end()
  } catch {}
  pintailWire = undefined
  pintailProcess.kill('SIGTERM')
  await pintailProcess.exited
  pintailProcess = undefined
}

function tableName(index: number) {
  return `m_${String(index).padStart(2, '0')}`
}

async function main() {
  const host = await dockerHost()
  await docker('rm', '--force', '--volumes', CONTAINER).catch(() => undefined)
  for (const list of [cases, generatedCases, addedCases, narrowedCases, scenarios] as Array<Array<{ name: string }>>) {
    if (ONLY) list.splice(0, list.length, ...list.filter((entry) => ONLY.test(entry.name)))
  }
  log(`starting ${SOURCE_IMAGE} as ${CONTAINER}`)
  await docker(
    'run', '--detach', '--name', CONTAINER,
    '--publish', '0:3306',
    '--tmpfs', '/var/lib/mysql:rw,size=2g',
    '--env', 'MYSQL_ROOT_PASSWORD=pintail-root',
    '--env', 'MARIADB_ROOT_PASSWORD=pintail-root',
    '--env', `MYSQL_DATABASE=${DATABASE}`,
    SOURCE_IMAGE,
    '--server-id=943',
    '--log-bin=mysql-bin',
    '--binlog-format=ROW',
    '--binlog-row-image=FULL',
    `--binlog-row-metadata=${ROW_METADATA}`,
    ...(FLAVOR === 'mariadb' ? [] : ['--gtid-mode=ON', '--enforce-gtid-consistency=ON']),
    '--default-time-zone=+00:00',
    // The source's own default. Under it a narrowing ALTER clips instead of
    // failing, which is exactly the shape this gate is about.
    '--sql-mode=NO_ENGINE_SUBSTITUTION',
  )
  mysqlStarted = true
  const mysqlPort = await publishedPort(CONTAINER, 3306)
  mysqlConnection = await waitForMysql(host, mysqlPort)
  // Named zones, for the added-column cases that read a time through one.
  await docker(
    'exec', CONTAINER, 'sh', '-c',
    FLAVOR === 'mariadb'
      ? 'mariadb-tzinfo-to-sql /usr/share/zoneinfo 2>/dev/null | mariadb -uroot -ppintail-root mysql'
      : 'mysql_tzinfo_to_sql /usr/share/zoneinfo 2>/dev/null | mysql -uroot -ppintail-root mysql',
  )
  await sql(`USE ${DATABASE}`)
  await sql(`CREATE USER IF NOT EXISTS 'pintail'@'%' IDENTIFIED BY 'pintail'`)
  await sql(`GRANT SELECT, RELOAD, LOCK TABLES, REPLICATION SLAVE, REPLICATION CLIENT ON *.* TO 'pintail'@'%'`)

  // Row 1 carries the evidence: it is seeded before the migration and no
  // later write names it, so a difference there is the migration's doing and
  // nothing else. An edit that broke that would turn a stale-row check into a
  // check of the write that overwrote the staleness.
  for (const testCase of cases) {
    if (!testCase.rows.some((row) => row.startsWith('(1,'))) {
      throw new Error(`${testCase.name} does not seed the reserved row 1`)
    }
    const touched = testCase.writes.find((write) => /\bid\s*=\s*1\b/.test(write))
    if (touched) throw new Error(`${testCase.name} writes to the reserved row 1: ${touched}`)
  }

  log('seeding one table per migration family')
  for (const [index, testCase] of cases.entries()) {
    const table = tableName(index)
    await sql(`CREATE TABLE ${table} (id INT PRIMARY KEY, ${testCase.before}) DEFAULT CHARACTER SET utf8mb4`)
    await sql(`INSERT INTO ${table} (id, v) VALUES ${testCase.rows.join(', ')}`)
  }
  for (const [index, generated] of generatedCases.entries()) {
    const table = `g_${index}`
    await sql(
      `CREATE TABLE ${table} (id INT PRIMARY KEY, base INT NOT NULL, ` +
        `v INT GENERATED ALWAYS AS ${generated.before} ${generated.kind}) DEFAULT CHARACTER SET utf8mb4`,
    )
    await sql(`INSERT INTO ${table} (id, base) VALUES (1, 10), (2, 20)`)
  }
  for (const index of addedCases.keys()) {
    const table = addedTable(index)
    await sql(`CREATE TABLE ${table} (id INT PRIMARY KEY, d INT NULL) DEFAULT CHARACTER SET utf8mb4`)
    await sql(`INSERT INTO ${table} (id, d) VALUES (1, 10), (2, 20), (3, 30)`)
  }
  for (const [index, narrowed] of narrowedCases.entries()) {
    const table = narrowedTable(index)
    await sql(`CREATE TABLE ${table} (id INT PRIMARY KEY, ${narrowed.before}) DEFAULT CHARACTER SET utf8mb4`)
    await sql(`INSERT INTO ${table} VALUES ${narrowed.rows.join(', ')}`)
  }

  for (const [index, scenario] of scenarios.entries()) {
    for (const statement of scenario.setup) await sql(statement.replaceAll('{t}', scenarioTable(index)))
  }

  pintailBinary = process.env.PINTAIL_E2E_BINARY
    ? resolve(process.env.PINTAIL_E2E_BINARY)
    : await (async () => {
        log('building the release pintail binary')
        await command(['cargo', 'build', '--release', '-p', 'pintail'])
        const metadata = await command(['cargo', 'metadata', '--format-version', '1', '--no-deps'], { quiet: true })
        return join(JSON.parse(metadata.stdout).target_directory, 'release', 'pintail')
      })()
  pintailDataDir = mkdtempSync(join(tmpdir(), 'pintail-migrations-'))
  pintailHttpPort = await freePort()
  pintailWirePort = await freePort()
  pintailUrl = `http://127.0.0.1:${pintailHttpPort}`
  await startPintail()

  token = (
    await api<{ token: string }>('/api/auth/setup', {
      method: 'POST',
      auth: false,
      body: { email: 'migrations@pintail.local', password: 'migrations-gate-password' },
    })
  ).token
  databaseId = (
    await api<{ id: string }>('/api/databases', {
      method: 'POST',
      body: {
        name: DATABASE,
        dsn: `mysql://pintail:pintail@${dsnHost(host)}:${mysqlPort}/${DATABASE}`,
        mode: 'cdc',
      },
    })
  ).id
  wireSecret = (
    await api<{ secret: string }>(`/api/databases/${databaseId}/api-keys`, {
      method: 'POST',
      body: { name: 'migrations-gate', scopes: ['query', 'read'] },
    })
  ).secret
  await api(`/api/databases/${databaseId}/probe`)
  await api(`/api/databases/${databaseId}/snapshot`, { method: 'POST', body: { force: false } })
  for (let attempt = 0; ; attempt += 1) {
    const status = await api<{ state: string; tables: Array<{ last_error?: string }> }>(
      `/api/databases/${databaseId}/snapshot/status`,
    )
    if (status.state === 'error') {
      throw new Error(`snapshot failed: ${status.tables.map((t) => t.last_error).filter(Boolean).join('; ')}`)
    }
    if (status.state === 'streaming' || status.state === 'polling') break
    if (attempt > 600) throw new Error('snapshot did not complete within ten minutes')
    await Bun.sleep(1000)
  }
  log('streaming; every table mirrored before the first migration')

  // The mirror has to be right before the migrations start, or a later
  // difference proves nothing about them.
  for (const [index, testCase] of cases.entries()) {
    const table = tableName(index)
    const difference = await converge(table, testCase.projection ?? 'id, v', 45_000)
    record(table, testCase.name, 'mirrors the source before the migration', difference ? 'FAIL' : 'PASS', difference)
  }

  log('running one migration per table, with live writes after each')
  const untouched = new Map<string, number[]>()
  for (const [index, testCase] of cases.entries()) {
    const table = tableName(index)
    // Keep the first seeded row out of every later write: its value is the one
    // only the source rewrote, and the only evidence of a migration the mirror
    // adopted when it should not have.
    untouched.set(table, [1])
    // What the source itself does to the witness row is the premise the whole
    // case rests on, so it is measured rather than assumed: a family recorded
    // as rewriting that quietly stopped rewriting would leave a check that
    // passes without testing anything.
    const projection = testCase.projection ?? 'id, v'
    const witness = async () => sourceRow(`SELECT ${projection} FROM ${table} WHERE id = 1`)
    const before = await witness()
    await sql(`ALTER TABLE ${table} ${testCase.alter}`)
    const after = await witness()
    record(
      table,
      testCase.name,
      testCase.rewrites
        ? 'the source rewrote the row it already held'
        : 'the source left the row it already held alone',
      (after !== before) === testCase.rewrites ? 'PASS' : 'FAIL',
      (after !== before) === testCase.rewrites ? undefined : `${before} -> ${after}`,
    )
    for (const write of testCase.writes) await sql(write.replaceAll('{t}', table))
  }
  for (const [index, generated] of generatedCases.entries()) {
    const table = `g_${index}`
    untouched.set(table, [1])
    const witness = async () => sourceRow(`SELECT id, base, v FROM ${table} WHERE id = 1`)
    const before = await witness()
    await sql(`ALTER TABLE ${table} MODIFY v INT GENERATED ALWAYS AS ${generated.after} ${generated.kind}`)
    const after = await witness()
    record(
      table,
      generated.name,
      'the source recomputed the row it already held',
      after === before ? 'FAIL' : 'PASS',
      after === before ? `${before} was not recomputed` : undefined,
    )
    await sql(`INSERT INTO ${table} (id, base) VALUES (3, 30)`)
    await sql(`UPDATE ${table} SET base = 21 WHERE id = 2`)
  }
  for (const [index, added] of addedCases.entries()) {
    const table = addedTable(index)
    untouched.set(table, [1, 3])
    for (const statement of added.session ?? []) await sql(statement)
    for (const alter of added.alters) await sql(`ALTER TABLE ${table} ${alter}`)
    for (const statement of added.statements ?? []) await sql(statement.replaceAll('{t}', table))
    if (added.session) await sql("SET time_zone = '+00:00'")
    await sql(`INSERT INTO ${table} (id, d) VALUES (90, 900)`)
    await sql(`UPDATE ${table} SET d = 21 WHERE id = 2`)
  }
  for (const [index, narrowed] of narrowedCases.entries()) {
    const table = narrowedTable(index)
    untouched.set(table, [1])
    for (const write of narrowed.streamed ?? []) await sql(write.replaceAll('{t}', table))
    // An entry that is a whole statement names the table itself, so the
    // schema-qualified spelling an application's migration uses is run as
    // written.
    for (const alter of narrowed.alters) {
      await sql(
        /^ALTER\s+TABLE\s/i.test(alter)
          ? alter.replaceAll('{db}', DATABASE).replaceAll('{t}', table)
          : `ALTER TABLE ${table} ${alter}`,
      )
    }
    for (const write of narrowed.writes) await sql(write.replaceAll('{t}', table))
  }

  for (const [index, scenario] of scenarios.entries()) {
    untouched.set(scenarioTable(index), [1])
    if (!scenario.downtime) await scenario.run(scenarioTable(index))
    if (scenario.first) {
      await scenario.first.run(scenarioTable(index))
      const difference = await converge(scenarioTable(index), scenario.first.columns)
      record(scenarioTable(index), scenario.name, 'mirrors the first statements before it stops', difference ? 'FAIL' : 'PASS', difference)
    }
  }
  // The changes a stopped mirror meets all at once when it comes back.
  log('stopping the replica for the schema changes made while it is down')
  await stopPintail()
  for (const [index, scenario] of scenarios.entries()) {
    if (scenario.downtime) await scenario.run(scenarioTable(index))
  }
  await startPintail()

  const families = [
    ...cases.map((testCase, index) => ({
      table: tableName(index),
      name: testCase.name,
      columns: testCase.projection ?? 'id, v',
    })),
    ...generatedCases.map((generated, index) => ({
      table: `g_${index}`,
      name: generated.name,
      columns: 'id, base, v',
    })),
    ...addedCases.map((added, index) => ({
      table: addedTable(index),
      name: added.name,
      columns: added.projection,
    })),
    ...narrowedCases.map((narrowed, index) => ({
      table: narrowedTable(index),
      name: narrowed.name,
      columns: narrowed.projection ?? 'id, v',
    })),
    ...scenarios.map((scenario, index) => ({
      table: scenarioTable(index),
      name: scenario.name,
      columns: scenario.columns,
    })),
  ]
  log('checking every table against the source after its migration')
  for (const family of families) {
    const difference = await converge(family.table, family.columns)
    record(family.table, family.name, 'the whole table matches the source after the migration', difference ? 'FAIL' : 'PASS', difference)
    const stale = await compareUntouched(family.table, family.columns, untouched.get(family.table)!)
    record(family.table, family.name, 'rows the migration never wrote to are not stale', stale ? 'FAIL' : 'PASS', stale)
  }
  // How the replica took each plain migration: a table recopied where the
  // source rewrote nothing was out of service for no reason.
  const printed = pintailOutput.join('')
  for (const [index, testCase] of cases.entries()) {
    const table = tableName(index)
    const quarantine = printed
      .split('\n')
      .find((line) => line.includes(`table quarantined db=${databaseId} table=${table}:`))
    const expected = testCase.recopies ?? testCase.rewrites
    const ok = testCase.recopies === undefined ? !quarantine || testCase.rewrites : Boolean(quarantine) === expected
    record(
      table,
      testCase.name,
      quarantine ? 'taken by recopying the table' : 'taken without a quarantine',
      ok ? 'PASS' : 'FAIL',
      ok ? undefined : quarantine ?? 'expected a recopy and saw none',
    )
  }
  // How the replica took each added column, from the reason it printed: a
  // quarantine names the table and why it is recopied, an in-place change
  // names each column it filled.
  const output = pintailOutput.join('')
  for (const [index, added] of addedCases.entries()) {
    if (added.inPlace === undefined) continue
    const table = addedTable(index)
    const quarantine = output
      .split('\n')
      .find((line) => line.includes(`table quarantined db=${databaseId} table=${table}:`))
    const filled = output.includes(`cdc column added in place db=${databaseId} table=${table} `)
    const ok = added.inPlace ? !quarantine && filled : Boolean(quarantine)
    record(
      table,
      added.name,
      added.inPlace ? 'evolved in place, never quarantined' : 'recopied, with the reason given',
      ok ? 'PASS' : 'FAIL',
      ok ? undefined : quarantine ?? 'no quarantine line and no in-place line',
    )
  }
  // And how it took each narrowing: an adoption names the column and the
  // rewrite its rows ruled out, a recopy is a quarantine as above.
  for (const [index, narrowed] of narrowedCases.entries()) {
    if (!narrowed.path) continue
    const table = narrowedTable(index)
    const quarantine = output
      .split('\n')
      .find((line) => line.includes(`table quarantined db=${databaseId} table=${table}:`))
    const adopted = output.includes(`cdc column change adopted in place db=${databaseId} table=${table} `)
    const ok =
      narrowed.path === 'in place'
        ? !quarantine && adopted
        : narrowed.path === 'not quarantined'
          ? !quarantine
          : Boolean(quarantine) && !adopted
    record(
      table,
      narrowed.name,
      narrowed.path === 'in place'
        ? 'adopted in place on the evidence of its rows, never quarantined'
        : narrowed.path === 'not quarantined'
          ? 'taken without a quarantine'
          : 'recopied, with the reason given',
      ok ? 'PASS' : 'FAIL',
      ok ? undefined : quarantine ?? 'no quarantine line and no in-place line',
    )
  }

  // And how it took each scenario.
  for (const [index, scenario] of scenarios.entries()) {
    const table = scenarioTable(index)
    const quarantine = pintailOutput
      .join('')
      .split('\n')
      .find((line) => line.includes(`table quarantined db=${databaseId} table=${table}:`))
    const ok = scenario.recopies === undefined || scenario.recopies === Boolean(quarantine)
    record(
      table,
      scenario.name,
      quarantine ? 'taken by recopying the table' : 'taken without a quarantine',
      ok ? 'PASS' : 'FAIL',
      ok ? undefined : quarantine ?? 'expected a recopy and saw none',
    )
    if (scenario.quarantinesAtMost !== undefined) {
      const count = pintailOutput
        .join('')
        .split('\n')
        .filter((line) => line.includes(`table quarantined db=${databaseId} table=${table}:`)).length
      record(
        table,
        scenario.name,
        `quarantined at most ${scenario.quarantinesAtMost} times`,
        count <= scenario.quarantinesAtMost ? 'PASS' : 'FAIL',
        count <= scenario.quarantinesAtMost ? undefined : `quarantined ${count} times`,
      )
    }
  }

  log('restarting the replica and reading every table back from disk')
  await stopPintail()
  await startPintail()
  for (const family of families) {
    const difference = await converge(family.table, family.columns)
    record(family.table, family.name, 'the table still matches the source after a restart', difference ? 'FAIL' : 'PASS', difference)
  }

  publish()
}

function publish() {
  const failed = results.filter((result) => result.status === 'FAIL')
  const lines = [
    '# Pintail schema-migration differential gate',
    '',
    `Measured ${new Date().toISOString()} against \`${SOURCE_IMAGE}\`.`,
    '',
    `**${results.length - failed.length} passed, ${failed.length} failed.**`,
    '',
    '| Family | Check | Status | Detail |',
    '|---|---|---|---|',
    ...results.map(
      (result) =>
        `| ${result.family} | ${result.check} | ${result.status} | ${(result.detail ?? '')
          .split('\n')[0]
          .slice(0, 140)
          .replaceAll('|', '\\|')} |`,
    ),
    '',
  ]
  const report = lines.join('\n')
  Bun.write(process.env.PINTAIL_MIGRATIONS_REPORT ?? join(repository, 'tests/e2e/results-migrations.md'), report)
  console.log(report)
  if (failed.length) {
    console.error(`${failed.length} migration checks failed`)
    process.exitCode = 1
  }
}

async function teardown() {
  await stopPintail().catch(() => undefined)
  try {
    await mysqlConnection?.end()
  } catch {}
  if (pintailDataDir) rmSync(pintailDataDir, { recursive: true, force: true })
  if (mysqlStarted && process.env.PINTAIL_MIGRATIONS_KEEP !== '1') {
    await docker('rm', '--force', '--volumes', CONTAINER).catch(() => undefined)
  }
}

try {
  await main()
} catch (error) {
  console.error(error)
  process.exitCode = 1
} finally {
  await teardown()
}
