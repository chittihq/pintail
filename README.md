<h1 align="center">Pintail</h1>

<p align="center">A live analytical replica of your MySQL database, in one binary.</p>

<p align="center">
  <a href="https://github.com/chittihq/pintail/actions/workflows/ci.yml"><img src="https://github.com/chittihq/pintail/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/chittihq/pintail/actions/workflows/e2e.yml"><img src="https://github.com/chittihq/pintail/actions/workflows/e2e.yml/badge.svg" alt="E2E"></a>
  <a href="https://github.com/chittihq/pintail/releases"><img src="https://img.shields.io/github/v/release/chittihq/pintail?include_prereleases" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License"></a>
</p>

<p align="center">
  <img src="docs/assets/pintail-flow.svg" width="100%" alt="Animated diagram: a one-time snapshot copies MySQL into Pintail and hands over to CDC at its GTID; changes then stream from the binlog through the WAL and memtable into columnar files, and one query engine answers the mysql CLI, BI tools, apps and the dashboard.">
</p>

Pintail makes slow MySQL reports fast. Point it at a MySQL or MariaDB
server and it copies the data into a columnar store, keeps the copy in
sync from the binlog, and answers the queries MySQL struggles with: the
report that takes half an hour comes back in well under a second. Your
existing clients, BI tools and ORMs connect to Pintail the way they
connect to MySQL.

Everything ships in a single binary: storage, replication, the SQL engine,
a MySQL-compatible endpoint, and a web dashboard. The engine is written
from scratch in Rust, with no DuckDB or ClickHouse inside. Every design
decision is benchmarked rather than assumed, and the results are public,
including the queries where ClickHouse still wins.

## Features

- **Continuous sync.** Consistent initial snapshot, then row-level changes
  from the binlog (GTID or file position), or polling where the binlog is
  unavailable. Schema changes are followed. Works with the settings most
  servers already have, including managed MySQL.
- **MySQL wire protocol.** Any MySQL client, driver or BI tool connects
  with a database API key. Joins, subqueries, aggregates, window functions
  and CTEs: the parts of the dialect reports are made of, checked
  byte-for-byte against a real MySQL.
- **Columnar storage built for scans.** Compressed segments, merge-on-read
  over a write-ahead log, and results that are exact while changes are
  still streaming in.
- **Bounded by design.** Per-query and process-wide memory ceilings,
  spill to disk, and admission control that sheds overload as a MySQL
  error instead of unbounded latency.
- **Operations included.** A dashboard for databases, tables, replication
  state and dead letters; workspaces, members and API keys; S3-compatible
  backup and restore; an HTTP API for all of it.

## MySQL compatibility

![oracle](https://img.shields.io/badge/oracle-4%2C509%20of%204%2C509%20byte--exact-2ea44f) ![upstream suite](https://img.shields.io/badge/upstream%20suite-633%20files%20replayed-2ea44f) ![replication e2e](https://img.shields.io/badge/replication%20e2e-7%2C830%20checks-2ea44f) ![MySQL](https://img.shields.io/badge/MySQL-8.4%20and%208.0-0969da) ![crash recovery](https://img.shields.io/badge/crash%20recovery-38%20scenarios-2ea44f) ![generated SQL](https://img.shields.io/badge/generated%20SQL-100k%2B-6e7781)

Pintail answers queries meant for MySQL, so an answer that differs from
MySQL's is a bug. Every change to `dev` passes these gates against real
MySQL 8.4 and 8.0 servers before it merges.

| Gate | What it compares | Size | Last result |
|---|---|---:|---|
| Differential oracle | Each query's typed result on Pintail and on MySQL, byte for byte | 4,509 queries | 4,509 match; the [known-failure ledger](tests/sqllogic/tests/support/oracle_known_failures.json) is empty |
| Generated queries | Seeded, randomly composed queries, same comparison | 400 per run; 100,000+ in [banked sweeps](tests/sqllogic/fuzz-results.md) | no mismatch |
| MySQL's own regression suite | `mysql-test` from [mysql/mysql-server](https://github.com/mysql/mysql-server/tree/trunk/mysql-test/t), replayed statement by statement against Pintail and a live MySQL 8.4 | 633 files, 23,119 SELECTs replayed | [10,573 of 10,665 compared match](tests/mtr/results.md); MariaDB's suite is replayed beside it |
| Storage layouts | The same answers from memtable, flushed, mixed, compacted and reopened data, and under forced spill | 5 layouts | match |
| Replication, end to end | A real MySQL replicated through snapshot, change capture and schema changes, then queried over the wire | 7,830 passing checks on MySQL 8.4, 7,830 on 8.0 | [0 failed](tests/e2e/results.md) |
| Crash recovery | Faults mid-write and `kill -9`, then every table compared | 38 scenarios, 692 checks | [0 failed](tests/e2e/results-recovery.md) |
| Clients | JDBC, Go, Python, Bun and the `mysql` CLI against the wire endpoint | 5 client stacks | pass |

The upstream suite is the one corpus nobody here wrote: thirty years of
what MySQL's own developers thought was worth checking, which is why it
finds edges an oracle we designed does not.

Only the SELECTs are compared, because answering SELECTs is the whole of
what Pintail offers — it is a read-only replica, so the writes in those
files are fixtures that put tables into a state rather than behaviour to
check. They are not untested: replayed in replica mode, every `INSERT`,
`UPDATE` and `ALTER` runs on a real MySQL and reaches Pintail through the
binlog, and the SELECT that follows is what proves the capture was
faithful.

The number needs its denominator. Of 23,119 SELECTs replayed, 10,665
reached a comparison and 10,573 match byte for byte: **99.1% agreement**.
The remaining comparisons contain 92 row mismatches and no column-name
mismatches. That percentage leaves out 496 SELECTs that differed only after
Pintail refused a session statement MySQL accepted, which says nothing about
the answer while the two sessions differ; counted as mismatches it is 94.7%. This is the local read replay; replication has a separate gate.

Another 12,454 SELECTs were not compared: 6,093 read tables changed by
statements a local database cannot follow, 3,363 could not execute in
Pintail, 525 were refused by MySQL, 1,977 were classified as volatile, and
the 496 above differed while the sessions did. Legacy
encodings are a substantial source of limitations: decoded text alone
cannot reproduce source byte lengths, `HEX()` or collation weights. These
categories stay visible rather than being folded into an agreement rate.
The suite is replayed against a live server rather than vendored, so no
upstream test file lives in this repository.

Which MySQL functions and operators are implemented, and which are
differentially tested, is inventoried in [parity.md](parity.md) and
[docs/mysql-parity](docs/mysql-parity/). What does not match yet is in
[docs/limitations.md](docs/limitations.md).

## Quick start

Pintail ships as a public image, `ghcr.io/chittihq/pintail`, for
linux/amd64 and linux/arm64. Save this as `docker-compose.yml`:

```yaml
services:
  pintail:
    image: ghcr.io/chittihq/pintail:0.1.6
    ports:
      - "8080:8080"   # dashboard and HTTP API
      - "3306:3306"   # MySQL wire endpoint
    volumes:
      - pintail-data:/var/lib/pintail
    restart: unless-stopped

volumes:
  pintail-data:
```

Then:

```sh
docker compose up --detach
docker compose logs pintail   # the first boot prints the generated secrets once
```

Open <http://127.0.0.1:8080>, create the first admin, and choose **Add
database**. Give Pintail your MySQL connection string, let it check the
server (it recommends a sync mode), and start the first copy. Once the
state reads *Streaming* or *Polling*, you can query.

Keep the `pintail-data` volume: it holds the replica, the metadata and the
first-boot secrets. Put a TLS terminator in front of port 8080 for
anything beyond localhost. The repository's
[docker-compose.yml](docker-compose.yml) is the production-ready version
of the file above, with a memory limit, a health check and every
environment variable documented.

### One-line install on a Linux server

```sh
curl -fsSL https://raw.githubusercontent.com/chittihq/pintail/dev/scripts/install.sh | sh
```

The script installs Docker and the Compose plugin if they are missing,
writes the compose file above to `/opt/pintail`, starts the latest release,
waits for it to report healthy, and prints the dashboard address and the
first-boot secrets. Re-running it upgrades an existing installation and
leaves its configuration alone. `PINTAIL_VERSION`, `PINTAIL_DIR`,
`PINTAIL_HTTP_PORT` and `PINTAIL_WIRE_PORT` in the environment override the
defaults, and [scripts/install.sh](scripts/install.sh) is short enough to
read first.

To keep the service off the public internet, publish it on one address
rather than filtering it afterwards: set `PINTAIL_BIND` to the host's
private address, for example its Tailscale or WireGuard one, and Docker
binds the ports there and nowhere else. A host firewall is not a
substitute, because Docker's own NAT rules are consulted before the
filter rules `ufw` and `firewalld` manage.

MySQL 5.7, 8.x and MariaDB are supported as sources.

## Querying

Create a database API key with the `query` scope in the dashboard. The
database name is the username and the key is the password:

```sh
MYSQL_PWD='pk_your_key' mysql \
  --protocol=tcp \
  --host=127.0.0.1 \
  --port=3306 \
  --user=analytics \
  --database=analytics
```

The wire endpoint speaks `caching_sha2_password` and
`mysql_native_password`, so the `mysql` CLI, mysql2, PyMySQL, DBeaver,
Metabase, Prisma, Drizzle and Sequelize all work unchanged. How closely
the answers match MySQL, and how that is tested, is under
[MySQL compatibility](#mysql-compatibility).

## How it works

Pintail keeps its own copy of your data, organized for scanning millions
of rows at a time, and applies changes from MySQL continuously. Every
query answers from the up-to-date, merged view: there is no "eventually
correct" mode, and results stay fast while data is streaming in. The
internals are written up in [docs/architecture.md](docs/architecture.md)
and [docs/format.md](docs/format.md).

## Benchmarks

<!-- benchmark:begin -->

Eight reporting queries over 20,000,000 rows, with MySQL, Pintail and
ClickHouse each in identical containers (8 CPUs, 8 GB). A result only counts
if it exactly matches MySQL's answer. Two numbers matter here and they say
different things, so they are reported separately rather than averaged into
one headline.

**Engine speed — memo off, both engines execute.** The same eight
queries against Pintail restarted with its settled aggregate memo off,
on the same replica as the memo table below. This is the honest
engine-speed comparison, and ClickHouse is still faster on the grouped
and joined shapes.

| Query | MySQL | Pintail (no memo) | CH RMT+FINAL | vs CH |
|---|---:|---:|---:|---:|
| Full table count | 942 ms | 3.3 ms | 12 ms | 3.73× |
| Filtered count | 469 ms | 8 ms | 20 ms | 2.44× |
| Group by status | 41,610 ms | 24 ms | 58 ms | 2.42× |
| Region × status breakdown | 13,238 ms | 28 ms | 107 ms | 3.79× |
| Monthly revenue (2023) | 7,246 ms | 22 ms | 34 ms | 1.53× |
| Top 10 spenders | 1,453,031 ms | 50 ms | 163 ms | 3.24× |
| Regional analytics | 83,502 ms | 101 ms | 119 ms | 1.18× |
| Join users + orders | 1,449,158 ms | 35 ms | 234 ms | 6.73× |

**Repeated queries — memo hit vs execution.** Pintail keeps an exact-result
memo for aggregates over a settled snapshot, invalidated by any ingest, so
re-running the same query on an unchanged replica is served from it.
ClickHouse's query cache is off, so this compares Pintail's cache against
ClickHouse's execution. It is neither a cache-against-cache comparison
(ClickHouse's query cache would also answer a repeat) nor a measure of
engine speed; issue #36 tracks measuring both caches and their freshness
after ingestion.

| Query | MySQL | Pintail (memo) | CH RMT+FINAL |
|---|---:|---:|---:|
| Full table count | 942 ms | 0.8 ms | 5.9 ms |
| Filtered count | 469 ms | 1.1 ms | 15 ms |
| Group by status | 41,610 ms | 1.6 ms | 48 ms |
| Region × status breakdown | 13,238 ms | 1.2 ms | 97 ms |
| Monthly revenue (2023) | 7,246 ms | 1.7 ms | 34 ms |
| Top 10 spenders | 1,453,031 ms | 1.5 ms | 118 ms |
| Regional analytics | 83,502 ms | 0.8 ms | 84 ms |
| Join users + orders | 1,449,158 ms | 0.7 ms | 129 ms |

**Novel queries — memo-cold constants.** Distinct predicate variants the
memo has never seen, run once per engine with no warmup, so neither the
memo nor any plan cache is warm. A second, independent read on the same
engine-speed question above.

| Query | MySQL | Pintail | CH RMT+FINAL | vs CH |
|---|---:|---:|---:|---:|
| Filtered count, novel constant | 697 ms | 1.1 ms | 31 ms | 27.73× |
| Group by region (novel group column) | 15,229 ms | 23 ms | 56 ms | 2.45× |
| Monthly revenue, novel year | 19,042 ms | 23 ms | 40 ms | 1.71× |
| Regional analytics, novel range | 105,026 ms | 67 ms | 114 ms | 1.70× |

**Concurrency — mixed Q2–Q8.** Simultaneous clients, each call taking the
next of Q2 through Q8 in turn, against both engines executing (memo off,
query cache off). Completed queries per second and the p95 latency, which
together show whether an engine holds its latency while it adds throughput.

| Clients | Pintail /s | Pintail p95 | CH /s | CH p95 |
|---:|---:|---:|---:|---:|
| 1 | 22.2 | 103 ms | 8.7 | 239 ms |
| 4 | 30.1 | 289 ms | 5.8 | 1296 ms |
| 8 | 48.9 | 348 ms | 5.1 | 2978 ms |
| 16 | 79.5 | 445 ms | 4.8 | 8022 ms |

ClickHouse is measured in both configurations: plain `MergeTree` for its
raw-speed ceiling, and `ReplacingMergeTree` read with `final = 1`, which is
the comparable one because it does the merge-on-read work a CDC replica owes
on every read. Full numbers, including the MergeTree column and per-query
resource use, are in [benchmark/results.md](benchmark/results.md). Reproduce
them with:

```sh
(cd benchmark && bun install --frozen-lockfile && bun run benchmark)
```

Caveats worth stating plainly: one synthetic dataset and eight query shapes,
on a shared host, measured as
`warm: 2 warmup + 15 measured; cold: 5 distinct memo-cold variants; MySQL baseline reused from 2026-12-29T05:52:18.070Z`. Enough to characterise these
queries and not enough to support a general claim about either engine. MySQL
runs with a 1 GB buffer pool, so its column is a baseline being escaped
rather than a tuned competitor.

<sub>Generated from `benchmark/results.json` (2026-12-29T05:55:45.512Z) by
`benchmark/render-readme-table.ts` — do not edit by hand.</sub>

<!-- benchmark:end -->

The 0.1.10 figures come from a 16-vCPU cloud host that other machines on the
same hardware most likely slowed down: its load was not recorded, and both
engines were slow on it. Pintail completed 789 `COUNT(*)` per second at 16
clients there, and the same build about 7,400 in the comparison below. A second
measurement, on a host whose load was watched, did not finish: MySQL was still
waiting for the disk after 90 minutes. So this table cannot be compared line by
line with those of earlier releases. Measured in alternation on one host, 0.1.10
is no slower than 0.1.9 on any of the eight queries: over two runs each is
within 5% over HTTP, and `COUNT(*)` at 16 clients is level. The rounds are in
[the qualification study](benchmark/evidence/q05-join-qualification.md). MySQL
suffers most from the disk: its data does not fit its buffer pool, and the two
queries that read the whole table through an index waited for many minutes
each. Take its column as the cost of that disk and not as a measure of MySQL.

A 30-minute CDC soak that streams 5,500 changes per second while
continuously checking the copy stays identical is recorded in
[tests/loadgen/results.md](tests/loadgen/results.md), and a concurrency
sweep of simultaneous clients, including a memory-constrained profile, in
[tests/load/results.md](tests/load/results.md).

## Configuration

Configuration precedence is CLI flags, then `PINTAIL_*` environment
variables, then `pintail.toml`. Every option is described in
[pintail.example.toml](pintail.example.toml) and `pintail --help`.
`PINTAIL_LOG` selects verbosity (`error`, `warn`, `info`, `debug`); no log line
carries a DSN, API key secret, invite token, session JWT or row value.
`PINTAIL_SQL_MODE` sets the wire listener's initial session SQL mode and
the value restored by `SET sql_mode=DEFAULT`; an empty value selects permissive mode.

## Documentation

| Document | What it covers |
|---|---|
| [docs/architecture.md](docs/architecture.md) | How replication, storage and the query engine fit together |
| [docs/format.md](docs/format.md) | The on-disk segment and WAL format |
| [parity.md](parity.md) | MySQL features Pintail implements |
| [docs/limitations.md](docs/limitations.md) | Known gaps and unsupported cases |
| [docs/decisions.md](docs/decisions.md) | Design decisions, including the ideas that were measured and rejected |
| [docs/verification.md](docs/verification.md) | The oracle, end-to-end, browser and benchmark gates |
| [docs/development.md](docs/development.md) | Working on the codebase |
| [CHANGELOG.md](CHANGELOG.md) | Release notes |

## Status

Pintail is pre-1.0 and single-node. The replica is read-only by design.
It is tested hard: the suites crash the process mid-write and verify
nothing is lost, boot a real MySQL and throw writes, schema changes and
`kill -9` at the pair, then check every table still matches exactly.
Pintail mirrors your MySQL data, so losing a Pintail node loses nothing.
Do not make it your only copy of anything.

## Development

```sh
# Dashboard assets, embedded into the binary at build time
(cd packages/dashboard && bun install --frozen-lockfile && bun run generate)

# Build and run
cargo run --release -- --data-dir ./data

# Lint and unit tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Rust 1.95 or newer and Bun. The full release gate, which needs Docker and
real MySQL containers, is documented in
[docs/verification.md](docs/verification.md).

## Contributing

Bug reports with a failing query are gold, and so are MySQL compatibility
gaps: the oracle can only generate what we thought to generate. Two things
save a review round-trip when working on the engine:

- The codebase forbids `unsafe`, and performance claims need evidence.
  Contested designs get a checksum-verified experiment in `experiments/`
  before they are adopted; [docs/decisions.md](docs/decisions.md) records
  what was tried and why.
- `cargo fmt`, a clippy-clean build with `pedantic` on and warnings as
  errors, and a green `cargo test --workspace` are the baseline.

## Acknowledgements

Building from scratch does not mean inventing from scratch.

- The merge-on-read range classification started from reading ClickHouse's
  `PartsSplitter`, and ClickHouse is the benchmark target that keeps us
  honest. The ScyllaDB and DuckDB sources shaped several storage and
  executor decisions; what was adopted and what lost in our measurements
  is logged in `experiments/RESULTS.md`.
- String columns use the 16-byte German-string views from the
  [Umbra paper](https://www.cidrdb.org/cidr2020/papers/p29-neumann-cidr20.pdf)
  by Neumann and Freitag.
- Date arithmetic is Howard Hinnant's
  [civil-date algorithms](https://howardhinnant.github.io/date_algorithms.html).
- The MySQL frontend stands on
  [sqlparser-rs](https://github.com/apache/datafusion-sqlparser-rs); the
  wire protocol is a from-scratch crate; the engine leans on rayon, zstd,
  lz4_flex and xxHash daily.

## License

[Apache-2.0](LICENSE).
