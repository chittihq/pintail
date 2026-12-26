# Architecture decisions

### Bun is the dashboard package manager

The goal specification originally named pnpm in the repository layout. The
owner subsequently directed Pintail to use Bun instead. Bun now owns dependency
installation, the lockfile, local scripts, CI, and container dashboard builds;
Yarn and pnpm artifacts are not accepted. This changes build tooling only and
does not change the Nuxt 4 plus shadcn-vue dashboard decision.

### Dashboard output is generated, not versioned

Nuxt's static output contains per-build identifiers and timestamps, so
committing `.output/public` creates unrelated diffs after every verification
run. `pintail-api` instead generates the dashboard when its source inputs
change and embeds that exact output. CI and the container build generate once,
then set `PINTAIL_DASHBOARD_PREBUILT=1` for the immediately following Cargo
build. The generated directory stays ignored.

### SQL parsing may use sqlparser-rs

Pintail will use `sqlparser-rs` with its MySQL dialect when the query and
replication milestones introduce SQL parsing. This is the specification's
pre-approved engine-adjacent exception: Pintail will still own its bound AST,
type semantics, planner, optimizer, and vectorized executor.

### Growing the stack may use stacker

A tree is read, repaired and dropped by functions that call themselves, and a
stack that runs out ends the process: it is no error that could be handled.
`stacker` runs such work on a larger stack made for it. Growing the stack
needs code this workspace forbids itself, `sqlparser-rs` already brings the
crate, and it is the second engine-adjacent exception the owner approved, on
2026-12-25. It is used where a statement is parsed and where a tree too deep to
be bound is dropped. It does not replace the limits on how deep a statement
gets, because copying and dropping a bound query is generated code that cannot
ask for more.

Every thread that runs statements therefore has a stack of 128 MiB (owner
decision, 2026-12-25), which the largest statement the limits let through does
not fill. The limits are on what makes a tree deep: operators and queries as
they are written, and the levels of the plan, which are worked out from the
bound query itself whenever it becomes the input of another. A test takes each
way in which one query comes to stand inside another to just below the limit,
on such a stack. Chains of `AND` and `OR` are balanced instead, and so is every
condition that is built from a list, so their length does not count.

### SQLite is control-plane storage only

The embedded SQLite database stores metadata, settings, checkpoints, jobs, and
other operational state. It is never part of the analytical data path; table
data, indexes, WAL records, and execution remain Pintail-owned formats and
implementations.

### Storage data uses Pintail-owned binary formats

The M1 data path uses no serialization or database engine crate. Pintail owns
the WAL, manifest, PTSEG column layout, adaptive encodings, checksums,
merge-on-read, snapshots, and compaction rules. `xxhash-rust`, `lz4_flex`, and
`zstd` provide only the utility checksum/compression primitives permitted by
the specification. Format version 1 is documented byte-for-byte in
`docs/format.md`.

### Compaction scheduling stays outside the table core

The storage core performs at most one size-tier compaction and reclamation
step when an ingest crosses its memtable budget, reports compaction debt, and
yields between input segments. It does not create an unsupervised thread per
open table. The replication supervisor will own background scheduling when
the ingestion task tree is introduced, calling the bounded per-table
maintenance API from its managed worker. This is a deliberate staging
deviation from §5.1's final “background, per table” topology: M1 has no
executor, query scheduler, or supervisor lifetime to own and stop those
threads safely.

### Codec chunks are independently checksummed blocks

PTSEG treats each target-sized, independently checksummed block as the codec
chunk. Dictionary selection and dictionary bytes therefore belong to one
block rather than being shared across every block of a physical column. This
narrows corruption and decode scope, keeps block pruning independently
seekable, and bounds dictionary memory. It is the storage format's explicit
interpretation of §5.2's “dict per chunk”; `docs/format.md` uses “block”
consistently for that unit.

### Metadata queries use a catalog-backed compatibility path

`SHOW`, `DESCRIBE`, and the initial `information_schema` tables are immutable
catalog views rather than analytical storage tables. They share the MySQL
parser and typed result model, but do not create PTSEG snapshots merely to
answer control metadata. The compatibility path is deliberately restricted
to deterministic metadata query shapes and rejects unsupported expressions;
ordinary table queries still pass through Pintail's binder, logical planner,
optimizer, physical planner, and vectorized executor.

### Uncorrelated subqueries materialize once

M2 binds table-reading scalar and `IN` subqueries as typed nested queries and
executes each once before compiling the containing physical expression.
Materialized values count against the parent query's hard memory cap. This
keeps uncorrelated semantics deterministic without introducing a hidden
nested-loop executor. Correlated subqueries remain explicit errors until a
decorrelation or parameterized-plan design can preserve both correctness and
bounded execution.

### Projected scans parallelize independent segment work

Projected scans use a Pintail-owned Rayon thread pool, a data-path CPU utility
explicitly permitted by the goal specification. Header/zone-map reads and late
column fetches run in parallel per segment; max-version and tombstone winner
resolution remains deterministic and single-owner after the parallel results
return. This preserves merge-on-read correctness, isolates scan scheduling
from Rayon's process-global pool, and avoids exposing storage internals to the
async runtime.

### Key pruning requires explicit catalog provenance

Catalog table entries carry stable source-column IDs for each physical key
component. The executor never infers that the first visible column produced
the first storage-key component: append-row IDs, reordered schemas, and source
index choices make that inference unsafe. M2 range pruning is therefore
restricted to an explicitly declared single `Int64` or `UInt64` key and an
exact or losslessly convertible integer literal. Every other predicate falls
back to a correct full physical-key range.

### Aggregate pushdown requires a proof

The v1 optimizer pushes an aggregate through a cross join only when the
discarded input is unreferenced, predicate-free, and has exact catalog
cardinality one. Pintail does not yet catalog foreign-key or uniqueness
relationships rich enough to prove broader join/aggregate rewrites safe.
Rule coverage stays narrow rather than relying on optimistic cardinality
assumptions that could change results.

### M3 logical types reuse PTSEG version-one carriers

M3 records exact source widths, decimal precision/scale, and temporal
fractional precision in Pintail schemas and schema fingerprints. PTSEG and WAL
version one continue to encode the six physical scalar carriers established in
M1: narrow signed and unsigned integers use their 64-bit carrier, `Float32`
uses the 64-bit float carrier, and decimal, date, date-time, time, and JSON use
canonical UTF-8. Probe-time range validation prevents a narrow source value
from escaping its logical width; decimal text is lossless.

This deliberately avoids an after-M2 format rewrite or an unversioned tag
reinterpretation. It deviates from the goal's proposed i128/date integer
physical representations, so the limitation is explicit: exact decimal query
arithmetic remains future work even though snapshot and storage fidelity are
lossless. A future native representation requires a new storage format
version and migration design.

### Resumes retain the first snapshot handoff position

The control plane inserts the snapshot-to-stream checkpoint once. A restarted
snapshot opens new consistent source transactions and skips durable chunks,
but it never advances that checkpoint. M4 can therefore replay every source
change since the first attempt and make mixed-attempt chunks converge.
Replacing the position on restart would silently lose changes made to a chunk
that had already completed.

Direct snapshot chunks publish immutable segments before atomically marking
their SQLite journal entry complete. A crash in that narrow interval may
publish the same version-zero keys twice on retry; mandatory merge-on-read
makes the replay invisible, and compaction later removes the redundant
version. Snapshot traffic consequently bypasses both the mutable table and
WAL without weakening recovery.

### mysql_async uses its minimal Rust feature set

The source client is the specification-approved `mysql_async` crate. Pintail
enables its `minimal-rust`, Rustls, and ring features instead of the default
feature set so the workspace kept its declared MSRV (1.85 then) and does not
pull a native TLS dependency. Snapshot tests exercise the resulting client
against MySQL 5.7, MySQL 8.4, and MariaDB 11.

### CDC checkpoints follow every synchronized table WAL

M4 buffers one source transaction and groups its mutations by target. Each
table accepts its deterministic batch into the WAL, then every touched WAL is
synchronized. Only after all those calls succeed does one SQLite transaction
advance the source coordinate and table state. A failure before SQLite commit
replays the transaction; a failure after it cannot lose a WAL-backed row.

Independent table WALs mean a storage failure can leave a prefix of table
batches accepted without advancing the global coordinate. Replay is safe
because keyed rows carry the same source version. Append-mode INSERTs use that
version as their storage key through the CDC-specific ingest path, rather than
allocating a new local row ID.

### File/position versions allocate non-overlapping fields

The prose design describes the binlog file index, end position, and
intra-event counter conceptually. M4 encodes them as 16 file-index bits, 32
event-position bits, and 16 ordinal bits. GTID versions use 48 sequence bits
and the same ordinal field. This makes ordering and replay deterministic
without overlapping bit ranges; exceeding a field returns an explicit decode
error.

GTID versions later became 40 slot bits over 24 ordinal bits, where a
transaction's slot is its sequence plus a carry. A transaction with more
mutations than a slot numbers keeps counting into the following slots, and
closing it adds those slots to the carry, so every later transaction starts
above it. The carry is stored in the metadata transaction that stores the
checkpoint: a replay from a checkpoint numbers its transactions exactly as
the first pass did, and no transaction size forces a recopy.

### MariaDB resumes from its captured classic coordinate

The selected protocol client parses MariaDB row events but does not encode the
MariaDB GTID dump request. Snapshot capture therefore retains both
`gtid_binlog_pos` and `SHOW MASTER STATUS`; M4 uses the latter for MariaDB and
persists file/position after its first commit. Live tests cover MariaDB 11,
including its extra query/metadata commit boundaries.

MariaDB rotate events decoded by this dependency may expose trailing
non-filename bytes. Pintail accepts only the ASCII binlog filename prefix
before persisting that event, while file availability is independently
validated with `SHOW BINARY LOGS`.

### Purge recovery replaces a table generation

A missing checkpoint cannot be repaired incrementally. M4 marks the database
and all included tables `needs_resync`, publishes an empty manifest generation
for every target, clears the old snapshot journal and coordinate, and runs one
new consistent snapshot. Existing readers retain the previous manifest and
segments until their snapshots release; new readers see only the replacement
generation. One automatic attempt per runner prevents an unbounded resnapshot
loop on a source whose retention policy is still unsafe.

### Cheap polling tokens are advisory

Count plus maximum cursor/key is a low-cost activity signal, not a correctness
proof. A delete and insert can leave both values unchanged, and a new row can
reuse the current maximum timestamp. Pintail therefore records and reports the
cheap token but does not use an unchanged value to skip the strategy-specific
check: cursor tables reread their inclusive boundary, keyed cursor-less tables
compare aggregate chunks, and append tables compare their complete generation.
No-op suppression keeps these checks from adding row-storage writes when the
source is unchanged.

This deliberately strengthens §9's “only then sync” wording. Treating the token
as a hard gate would reproduce the count-neutral blind spot that Pintail exists
to close.

### Live DDL evolution preserves source-column identity

Pure ADD COLUMN and DROP COLUMN events re-probe the source, retain stable IDs
for unchanged columns, allocate new IDs monotonically, and publish a new table
schema generation. Old segments resolve an added nullable column as NULL and
retain dropped bytes until normal rewriting. Pinned readers continue using the
schema generation they opened.

Any ALTER operation other than a pure add/drop, a physical-key change, or a
same-name physical-type change quarantines only that table and records the DDL
as durable schema history. This is more conservative than trying to infer
compatible index/default-only changes from SQL text, but preserves the
per-database stream for unrelated tables and cannot silently reinterpret stored
bytes.

### Reconciliation is paginated but currently materializes keysets

M5 reads source keys with composite-safe keyset pagination, then compares the
complete source and visible-replica keysets in memory before emitting
tombstones. This provides exact delete repair and avoids OFFSET instability,
but does not yet implement the bloom-assisted streaming anti-join suggested in
§9. The later operations milestone may bound memory by partitioning or a
disk-backed/bloom-assisted comparison without changing reconciliation
semantics.

### Poll cadence belongs to the replication supervisor

`pintail-poll` executes one deterministic cycle and accepts explicit requests
for full reconciliation or CDC-side cascade repair. It does not spawn timers.
The M8 per-database supervised task tree owns the 1-second probe, 5-second sync,
10-minute delete-reconcile, and CDC-cascade cadences so pause, shutdown,
backoff, and blast-radius behavior have one lifetime owner. This entry said
"hourly" for the cascade repair while the code shipped
`reconcile_interval_seconds` at 600 seconds; the code is what runs, so the
sentence is corrected to it rather than the other way round.

`reconcile_interval_seconds` (600 by default) is the polling reconciler's
interval and the upper bound of a flagged CDC table's cascade interval.
Below that bound a flagged table's interval adapts to what its pass costs:
`max(30 s, 4 x the last pass)`, so a pass never fills more than a quarter of
the time and a pass with nothing queued (which reads nothing) runs every 30
seconds. A flagged table whose cascading key does not reference a replicated
parent's primary key is compared in full and keeps the database's interval.
An operator who sets the interval below 30 seconds gets that interval.

### Cascade repair follows the parent's events, beside the stream

`MySQL` applies `ON DELETE/UPDATE CASCADE` and `SET NULL` inside InnoDB and
writes no row event for the child. The first repair found a damaged child by
its parent being absent from the replica, which misses every shape where the
parent key exists again (deleted and inserted, `REPLACE`, moved and reused)
and never fetched a row an `ON UPDATE CASCADE` moved into a child's primary
key; it also looked every referenced parent up one key at a time inside the
replication cycle.

The stream now queues, per flagged child, the old key of every parent row it
deletes and both keys of every parent row whose key moves (a tombstone and the
live row one ordinal after it: a key-moving `UPDATE` or a `REPLACE`), in the
metadata transaction that moves its checkpoint past those events. A crash
before that commit replays the events and queues them again; none is lost
after it. A queue past a million keys collapses into one marker that compares
the child in full.

A pass has two halves. Planning reads pinned replica snapshots taken, with
the queues, at the position the cycle starts from, and runs on a blocking
thread beside the stream: a child row referencing a queued key (or, on a
table's first pass in a process, a parent the replica lacks, found by merging
the sorted references with one key-ordered read of the parent) is a
candidate. A parent's candidates are also candidates' parents for its own
flagged children in the same plan, so a two-level cascade converges in one
pass. Applying runs inside a later cycle on the stores that cycle opened,
after the stream's last checkpoint: each candidate is verified against the
source by its own key and refreshed or tombstoned, and the source's children
of each queued key that the replica lacks are fetched and ingested. Repairs
are stamped above every version the replica holds.

Why the order is safe. The source is read after the stream's position, and
every later row event comes from after that position and versions above the
repair, so an event re-inserting a row the repair tombstoned (or deleting one
it refreshed) wins. An event between the stream's position and the source
read replays an older state over the repair only when an action changed the
row after that event; that action's parent event is itself after the stream's
position, so it is queued and the next pass repairs the row. Candidates from
the planning snapshot are never too few: a child row the stream wrote after
the snapshot reflects the source after every queued parent event, so it needs
no repair.

A child without a primary or unique key cannot be verified a row at a time,
and a multiset diff cannot tell an action from an insert the stream has not
applied yet; a queued key marks such a child `needs_resync`, which the
keyless policy then repairs (`auto_resync`) or leaves to the operator. A
table's failure is its own: logged with its reason, its queue kept, and the
other flagged tables repaired.

### Operator resync preserves the database-wide handoff

The table-action REST surface accepts a table name so operators can act from
the table that exposed drift or schema quarantine. Pintail owns one source
checkpoint per database: independently capturing one table while retaining the
older shared checkpoint could replay pre-snapshot binlog events over that table
and replace fresh values with stale ones. `resync` therefore started a force
resnapshot of every included table at first. It copies the one table now, and
records the position of that copy as the table's own fence: the stream passes
over the table's events up to there.

`reconcile` is table-local as well because it assigns versions
above the table's visible rows, synchronizes storage before metadata, and does
not advance the CDC source checkpoint.

### Wire authentication stores a protocol verifier

The MySQL native password handshake cannot be validated from the API key's
SHA-256 lookup digest: it requires `SHA1(SHA1(secret))` to recover and verify
the challenge response. New API keys therefore persist that 20-byte
double-SHA-1 verifier in addition to the existing SHA-256 digest. The plaintext
secret is still shown once and never stored, and HTTP bearer authentication
continues to use SHA-256.

Keys created before metadata schema version 6 have no recoverable native
verifier and must be rotated before use on the wire endpoint. This avoids a
cleartext-password plugin, which would require client-specific opt-ins or TLS
just to complete the standard compatibility gate.

### HTTP and wire share one replica query facade

Opening table stores, pinning snapshots, rebuilding the catalog, enforcing
query ceilings, and translating execution counters are client-independent
operations. M7 extracts them into `ReplicaEngine`; HTTP and MySQL protocol
handlers only authorize a database and encode the same typed `QueryOutput`.
This prevents metadata statements, read-only enforcement, visibility policy,
and pruning statistics from drifting between client surfaces.

The facade currently lives in `pintail-wire` because that milestone introduced
the second client and owns the protocol-facing result model. It delegates all
SQL semantics to `pintail-sql` and `pintail-exec`; it is not a dialect
translation layer. If another native client arrives, the facade can move to a
small client-neutral crate without changing either engine.

### Release memory bounds favor merge-on-read over forced compaction

The release soak exposed that whole-segment verification, overlapping scan
materialization, and large size-tier merges could each create an RSS spike
despite the executor's query budget. M9 changes these paths independently:
segment readers verify and seek through checksummed structures, overlapping
queries choose winners from system-column headers before late materializing
projected values, and compaction merges block-wise into bounded output
segments.

Default maintenance admitted at most 50,000 input rows to one compaction pass
then, and admits 8,000,000 now.
An oversized candidate is deliberately left as immutable segments and remains
correct through merge-on-read. This is a throughput and segment-count tradeoff,
not a semantic relaxation: forcing every eligible size tier to compact would
make the maintenance path exceed the memory behavior enforced by the release
gate. The limit can remain an engine option in v1 because exposing it without
a scheduler/debt model for deferred windows would imply an operational
contract Pintail does not yet provide.

## Decisions from the 2026-07-31 experiment lab (experiments/RESULTS.md)

The following were settled empirically on both reference machines (Apple M2 Pro
and the x86 docker host under pinned limits); see `experiments/RESULTS.md` for
numbers and `docs/engine-research/` for the source research. Per the lab's
rules, a technique is adopted only when it wins on both machines; sub-15%
margins prefer the simpler implementation.

### Executor moves to typed packed arrays

The `Vec<Value>` executor is replaced by typed columnar arrays with
Flat/Constant/Dictionary physical forms, selection vectors, validity masks
carrying an all-valid fast path, and ~1024-row vectors. `Value` remains only at
API, wire, and final-output boundaries. This completes the GOAL specification's
X100 design rather than amending it; e01 measured fused typed kernels at
memory bandwidth while every materialized intermediate cost 2-8x.

### Decimals and dates execute natively

DECIMAL becomes i128-scaled Decimal128 and dates become Date32/DateTime64 in
execution, populated by scan-time conversion from the current text carriers.
A PTSEG v2 with fixed-width encodings **was approved by the owner on
2026-07-31**: format-version bump, old segments stay readable, migration via
compaction rewrite. In the same ruling the owner **confirmed
`unsafe_code = "forbid"` stands**: kernels are autovectorizable scalar code
plus safe SIMD crates only; any per-kernel exception requires new profiling
evidence and a fresh ruling.

PTSEG v3 adds only adaptive block compression, not a new integer layout. e27
reproduced production payload shapes on Apple and Linux: FOR-packed and random
Float64 blocks expand under LZ4, while delta-packed keys and dictionary/text
blocks save 41-99.5%. Normal flushes therefore try LZ4 and keep it only at 5%
or greater savings; raw blocks carry compression tag `0`. Existing LZ4/zstd
segments remain readable and cold full-merge output remains zstd. This is not a
claim that the sub-15% decode differences beat the lab's performance threshold;
they are ties. The adoption instead enforces a storage invariant: normal-tier
compression may not expand a block, while retaining the 41-99.5% reductions on
compressible blocks. The 5% hysteresis keeps marginal size wins from adding a
decode step. The decision is identical on both reference targets.

### Merge-on-read uses granule-level sweep-line classification

Scans classify granule ranges against newer segments and the memtable using
the sparse index; non-overlapping granules take the direct fast path, only
overlapping granules pay a versioned merge, and fully-compacted segments skip
classification via `unique_keys`. Measured 29-35x under the realistic CDC
update pattern (recent-hot keys) and 8-11x under adversarial uniform updates
(e05, e11). Composite merge keys pack into u128 integers when they fit;
normalized memcmp byte keys are rejected for heap merges (e12: 17-61% slower
on both machines).

### Temporal reads use one stable replica policy

Source `DATE` and `DATETIME` values with zero components or an impossible
calendar date normalize to SQL `NULL` during both snapshot and CDC decoding.
The two ingestion paths share the same mapper, so an existing row and a later
change event cannot disagree. `YEAR 0` remains a valid year value, and invalid
`TIME` encodings fail decoding rather than becoming a plausible clock value.
This policy is independent of the querying connection's `sql_mode`: Pintail is
a read replica and does not reinterpret already-ingested source bytes when a
client changes modes. `SET sql_mode` is retained and echoed for client
compatibility but does not alter expression or temporal semantics.

`SYSTEM` means the process host timezone. Explicit session `time_zone` names
use the embedded IANA database, numeric offsets are fixed, fall-back folds take
the earlier offset, and nonexistent spring-forward local times produce `NULL`.
`CONVERT_TZ` always uses its explicit source and destination arguments, not the
session default. Operators that need host-independent behavior should set a
named zone or offset; a separate server-timezone setting would duplicate that
control without improving determinism.

Compound interval qualifiers remain deferred until captured workload demand
justifies maintaining a parser fork. sqlparser currently rejects those tokens
before binding, so the deferral is an explicit error rather than guessed date
arithmetic.

### Operator choices

Low-cardinality aggregation runs on dictionary codes with direct-array
accumulators and thread-local partials merged at finalize; radix two-phase
aggregation is reserved for beyond ~10k groups (e02). Joins use dense
direct-address tables when the build-key domain is dense (the common case for
MySQL auto-increment PKs), hashbrown otherwise, always with build-side min/max
join-filter pushdown into probe scans; semi-joins use dense bitmaps for dense
domains and blocked Bloom filters otherwise (e04). Top-K uses cutoff-guarded
per-thread heaps with the k-th value pushed into granule pruning (e03).
Scan morsels are 64K rows; scans saturate memory bandwidth well below core
count, so parallelism budget goes to aggregation and joins (e10).

### Techniques measured and rejected

Shared-atomic aggregation tables (ISA-inconsistent: 5x better than
thread-local hashmaps on x86, 3x worse on Apple Silicon; never beat
thread-local dense arrays). Hand-rolled FOR+bit-packed scanning (loses 2.2-6x
to plain scans; only the FastLanes transposed layout can change this and is
untested — e13). Length-classed string hash tables (tie with hashbrown).
The simplified Umbra unchained join table (lost to hashbrown on all-hit inner
probes on both machines; revisit only for miss-heavy workloads). Normalized
memcmp keys in heap merges (see above). Disabling Nagle's algorithm on
accepted wire connections (`TCP_NODELAY`): measured first on the unbuffered
packet writer, which issued two writes per packet, it made single-row and
small-result queries 2-4x slower; measured again once the writer buffered a
whole response into one write (e72), it was neutral within noise. The
buffering was the lever, and the socket option stays off.

### String columns execute as 16-byte views

German-string views (4-byte prefix, 12-byte inline, heap offset beyond) win
every equality workload on both machines and halve Vec<String> memory (e07).
The ordering-comparison kernel stays eligible for flat chars+offsets
specialization, which won ordering on x86.

### Clustering determines pruning value

e09 showed zone maps deliver 10-18x on clustered layouts and exactly nothing on
scattered ones. e29 isolated the remaining condition-cache niche: a repeated
non-zone-map predicate was 4.5-7.4x faster when its first scan covered only
1-15% of blocks, but 5% slower when scattered matches covered every block. The
production-shaped workload contains no qualifying repeated predicate, so a
cache stays deferred until observed reuse and block coverage satisfy that gate.
Optional clustering/ordering keys remain the broader pruning lever.

### Window functions and recursive CTEs are in scope after all

The goal specification listed "window functions and CTE recursion in SQL" as
out of scope for v1, and the query-engine section repeated them as explicitly
deferred. Both are now implemented in the forms real analytical workloads ask
for: `ROW_NUMBER`/`RANK`/`DENSE_RANK` and the standard aggregates over
`PARTITION BY` / `ORDER BY` with MySQL's default frames, and `WITH RECURSIVE`
in its canonical `anchor UNION [ALL] member` shape.

The reason for the change is that the deferral assumed these were conveniences.
They are not: BI tools generate windowed queries for ranking and running
totals by default, and a MySQL-dialect endpoint that rejects them fails on the
first dashboard a user points at it. Recursive CTEs carry the same weight for
hierarchy queries over self-referencing tables, which are ordinary in the
mirrored schemas Pintail targets.

`GOAL.md` is updated rather than contradicted, and `docs/limitations.md`
remains the authority on which shapes within these features are supported —
explicit frames, named windows, the positional window functions, and several
recursive-member restrictions are still absent.

### Clustering and replica reads are deferred to v2

Pintail v1 is a single node: one process holds the WAL, memtables, segments and
control plane for every mirrored database, and a restart or host failure takes
analytics offline for the length of its recovery. That boundary is deliberate,
not an oversight, and it is recorded in `docs/limitations.md` alongside the
`pintail_startup_milliseconds` metric that measures the resulting window.

The reason to defer rather than build is that the failure it protects against is
cheap here in a way it is not for a system of record. Pintail is derived: MySQL
holds the truth, and every byte in a replica is re-derivable by re-snapshotting.
The disaster-recovery story for the analytics tier is "re-add the database",
which needs no consensus protocol, no quorum, and no split-brain reasoning.
Adding clustering in v1 would buy availability during a restart at the cost of
the single-writer-per-table concurrency contract that keeps a from-scratch
storage engine tractable.

v2 direction, when it is justified by an operator who cannot absorb the restart
window: replica reads served from pinned manifest generations, which the
existing snapshot isolation already makes safe, before any attempt at
multi-writer clustering.

### The JOIN is the analytical gap, not the scan or the aggregate

With the result memo disabled so both engines compute, ClickHouse answers the
benchmark's join-and-group-by roughly 8.7x faster. Profiling and four
experiments locate the cause, and rule out the two explanations that look
obvious first.

It is not one slow function. A sampling profile attributes the query as
`build_hash_aggregate_scan` 34.2%, `resolve_join_group_plan` 22.3%,
`build_fused_inner_join_aggregate` 21.5% (of which the ICU collation key is
10.3%), `build_hash_join_state` 6.7%. Nothing dominates, which is itself the
finding: a gap of this size spread that evenly is a property of the shape, not
of a hotspot.

It is not parallelism either, though the profile invites that reading - rayon
workers sample overwhelmingly as idle. Measured at 2M rows on the same dataset:
1 thread 249ms, 2 threads 191ms, 4 threads 189ms, 8 threads 175ms, 10 threads
174ms. Ten cores buy 1.43x, which by Amdahl puts ~67% of the query on the
serial path and caps perfect parallelism at 1.50x. The workers are idle because
two thirds of the work cannot be handed to them. Partitioning harder buys at
most 4%.

What remains is the serial path's cost per row, and that is a representation
question. The scan is columnar, but the join materializes its build side as
`Vec<Vec<Value>>` - `crates/pintail-exec/src/execution/join.rs` contains ten
such types and zero uses of `ColumnVector` or `TypedValues` - and the group
plan keys a `HashMap` on `Vec<Value>`. `Value` is a 32-byte tagged enum, so a
two-column build row costs a 24-byte `Vec` header plus 64 bytes of cells, and
one heap allocation, where typed columns would carry eight bytes for the
integer key and roughly one for a dictionary-coded region. That is about ten
times the memory traffic, plus an allocation per row and a tag branch per cell
access - against a gap that needs 8.7x.

Two micro-optimisations were tried and measured at nothing: removing a
redundant per-row clone (175ms against 178ms) and memoising the collation key
(170-179ms against 175-178ms, reverted). Neither changes the representation,
which is consistent with the representation being the cost.

A later experiment narrowed this considerably, and the earlier framing above -
that the executor is broadly row-shaped - was too broad. Run on the same 2M
rows with the same aggregates, `q3` groups and aggregates WITHOUT a join in
24ms; `q8` adds the join and takes 172ms. The scan and aggregate machinery is
already competitive - ClickHouse answers the joined query in about 20ms - and
the join adds 148ms, 86% of the query. Nothing needs rewriting except the
join.

Within that, the build side is the surprise. It holds 100,000 users against
2,000,000 probe rows, yet `resolve_join_group_plan` and
`build_hash_join_state` together take roughly 40% of the query: about 690ns
per build row, against 50ns per probe row. Profiling inside the build shows
over half of it in `Clone::clone` and `memmove` - materialising each row as a
`Vec<Value>` and copying every cell, including an owned `String` per row for a
`region` column holding eight distinct values. Memory accounting, which looked
like a plausible culprit, is under 1%.

So the direction is to keep the columnar form through the join
rather than materialising rows: typed key columns, packed fixed-width join
keys instead of hashing a heap structure, and dictionary encoding for the text
that grouping repeats. That is a substantial piece of work on the executor's
core, not a tuning pass, and it should be entered deliberately with the
engine-speed track as its measure.

One caveat on the evidence: a row-count scaling sweep was run and discarded.
Measuring 0.5M through 4M back to back let the largest dataset evict the
smaller ones from page cache, and it reported 830ms for a 2M query that
measures 173-183ms warm. The thread-scaling numbers above avoid that - one
dataset, consecutive runs - which is why they are quoted and the sweep is not.

Dictionary-encoding the build side was then implemented and measured, and it
is slower. Storing build rows as interned cells - a per-bucket dictionary of
distinct text, a `Vec` of tagged cells, and rows addressed by offset - removed
the owned `String` per row that the profile pointed at, and cost 15-30% on
`q8` (214-239ms against 162-192ms, measured order-reversed in two interleaved
pairs). The reason is that the old path MOVED a whole `Vec<Value>` per row,
one memory operation, while interning walks every cell, hashes each text
value against the dictionary, and pushes cells one at a time. It then repays
that on the probe with a tag branch and a dictionary indirection per access.
The clone the profile attributed to the build side is real, but it is cheaper
than the bookkeeping that removes it. Reverted rather than kept.

Sampling the same query then found the actual cost, and it was not the row
representation at all: `resolve_join_group_plan` was 26% of the query, and
ICU sort-key generation inside it was 12.6% of non-idle samples. The plan
resolves group identity from the build side, collating the group column of
every build row - 250,000 of them - for a `region` column with eight distinct
values. Memoising the sort key by its text drops ICU to 0.3% of samples and
takes about 7% off the query (min 124-128ms against 135-137ms, two
interleaved pairs, n~150 per arm). The cache is capped, so a group column
with a distinct value per row degrades to the previous behaviour rather than
holding every string twice.

This supersedes the earlier note that "memoising the collation key" measured
at nothing. That attempt memoised a different key on a different path, and
was measured best-of-three, where the noise floor is wider than the effect.

The group column arrives dictionary-coded, and the plan throws that away.
Instrumenting the build side of `q8` shows the join key as a plain `UInt64`
projection and the `region` column as `DICT codes=4096 distinct=8` - storage
has already done the work of reducing it to eight values, and the batch still
carries the codes. `resolve_join_group_plan` never sees them: it runs after
`batch_row` has materialised each row into a `Vec<Value>`, by which point the
coding is gone and every row's group must be re-derived from its text -
encode a byte key, hash it, look it up, 250,000 times to answer a question
with eight possible answers.

That is what remains of the cost after the collation memo and FNV took it from
26% of the serial path to 12.3%. Resolving group identity during the build,
where the codes are still in hand, turns the per-row work into one array
index and leaves eight encodes per batch.

The obstacle is association, not arithmetic. The plan maps each bucket to its
rows' group indexes BY ADDRESS, which is only sound because the build has
finished and the map has stopped rehashing; resolving during the build would
take addresses that later move. The fix is for a bucket to carry its group
indexes beside its rows rather than in a separate map keyed by where it
happens to live - a mechanical change to the bucket type, and explicitly NOT
a change to the row representation, which is the thing that failed when it was
tried.

Resolving the group during the build was implemented and is 5% SLOWER. The
previous entry argued for it: the group column arrives dictionary-coded, plan
resolution re-derives group identity from text per row, and moving the work
into the build would keep the codes in reach. It also removed the per-probe-row
lookup that found a bucket's group indexes by its address. Measured on an idle
sixteen-core host with four interleaved rounds, it read 169-173ms against
160-167ms - no overlap between the arms. The likely mechanism is that the
second pass it replaced was a tight loop over already-materialised rows with
exact-sized allocations, while resolving inline adds a branch and a growing
per-bucket vector to a hot loop that runs once per build row. Reverted.

That is the second measured failure at the same target, and the two together
say something the profile could not: the per-row costs in the join are not
where the time is. So the question was put differently - not "what is slow"
but "how much of this runs on one core" - and the answer changes the program.

Speedup from one thread to sixteen, on an idle sixteen-core host, 2M rows,
minimum of a twelve-second window, forward and reversed:

  q3 (no join) 75ms -> 44 -> 29 -> 26 -> 24 -> 25   peak 3.12x at 12 threads
  q8 (join)   323ms -> 228 -> 180 -> 169 -> 165 -> 168  peak 1.96x at 12 threads

Fitting Amdahl: q3 is about 26% serial, ceiling 3.9x. q8 is about 47% serial,
ceiling 2.1x. THE JOIN IS HALF SERIAL - no number of cores takes it past
twice one core's speed.

Extrapolating the one-thread cost to the benchmark's 20M rows says the rest.
q3 at perfect sixteen-core scaling would answer in 47ms against ClickHouse's
69ms - ahead. q8 would be 202ms against 169ms - near parity. Our per-row cost
is already competitive; what we do not do is use the machine. The measured
4.5x execution gap and the 8.4x novel-query gap are, to a first approximation,
the difference between 3x scaling and 12x scaling.

This supersedes the framing of the earlier entries. "The join is the
analytical gap, not the scan or the aggregate" was drawn from a 2M-row local
profile; the benchmark's join-free `Q3` is 4.1x behind, so the gap is not
join-specific. And per-row tuning - cheaper hashing, memoised collation keys,
packed keys - helped precisely because those costs sat on the SERIAL path,
not because per-row work is expensive in general. The next work is to find
what runs serially and make it run in parallel: batch pulling and decode ahead
of the parallel aggregation are the first suspects, since the scan hands
batches out one at a time.

The join's serial 44% decomposes into a serial build and a serial gather.
Timing the phases directly, on an idle sixteen-core host, 2M rows:

                    1 thread     16 threads
  join build          44.4ms        45.0ms     does not scale at all
  probe: gather       34ms          28ms       does not scale at all
  probe: parallel    239ms          52ms       4.6x
  total              349ms         165ms       2.12x

Serial work is 73ms of the 165ms sixteen-thread query - 44%, which reproduces
the Amdahl fit from an unrelated method and is the reason to believe both.

The build does not scale because it is one thread walking batches, computing
keys and inserting into one map. The gather does not scale because a round of
batches is pulled - and decompressed - one at a time before being handed to
`par_iter`. The parallel remainder reaching only 4.6x is a separate question
and may be memory bandwidth rather than removable serial work; it should not
be assumed fixable.

Ranked by what is actually on the table: the build is 45ms, the gather 28ms.
An earlier reading of this that put the probe first confused "does not scale
perfectly" with "is serial" - the probe's serial part is the smaller of the
two.

Partitioning the build by key hash, so each thread owns a partition and the
probe routes through the same function, removes the larger block without a
merge step. Decoding a round's batches in parallel removes the other, and that
one also lands on every scan-and-aggregate query, not just joins.

Parallelising the build's inputs does nothing, which says what the build
actually costs. Key evaluation and row materialisation were moved across the
pool, leaving accounting, bounds, the map insert and the spill decision
serial and in order. The build phase read 47ms on sixteen threads against
45ms before, and 52ms on one thread against 44ms - slightly worse both ways,
from the pool's overhead and one extra vector. Reverted.

So the 45ms is not the per-row work fanned out; it is what remains. At 250,000
rows that is 180ns per row, and `q8` joins on `user_id`, which is UNIQUE -
every row is its own bucket. The build therefore does a quarter of a million
inserts into a map growing to a quarter of a million entries, cache-missing on
most of them, and a heap allocation per bucket for a row vector holding one
row. That is serial by nature and untouched by parallelising the inputs.

It is also, in hindsight, why dictionary-encoding the build side lost: it
added per-cell bookkeeping to a phase whose cost is map growth and allocation,
not cell handling.

Three measured failures now share a shape: each predicted a win from a phase's
share of the profile without first establishing WHICH operation inside that
phase dominates. The build's remaining 45ms and the gather's 28ms should be
decomposed - allocation against hashing against decode - before any further
code is written against them.

The build's cost is a cache problem, and a third of it is measurable as one.
Holding the build side, the key type and the probe size fixed and varying ONLY
the number of distinct keys - `q9` joins on a unique integer, `q10` on an
integer with eight values - the build phase reads 44.4ms against 28.9ms. So
35% of it is the large hash table: a quarter of a million inserts scattered
across a table far bigger than L2, each one a likely miss.

What it is NOT was established first, and each of those was a measurement:
fanning key evaluation and row materialisation across sixteen threads changed
the build by nothing; the map is already pre-sized per batch, so growth is
amortised; and swapping the system allocator for jemalloc moved it 1ms, which
rules out allocation despite two allocations per row.

That points at the standard answer rather than another guess. Radix-partition
the build by key hash so each partition's table is cache-resident, and give
each partition to a thread: the same change removes the cache misses AND the
serial fraction, which is why it is worth more than either alone. The grace
join already partitions by key hash for spilling, so the routing function and
its probe-side counterpart exist.

The remaining 28.9ms is per-row work independent of table size, and is NOT yet
decomposed. It should be, before anything is written against it - the same
discipline that turned three failures into this.

Parallelising the build's inserts across partitions changed the build by
nothing, and the reason narrows what is left. Each bin belongs to one
partition, so the inserts touch disjoint maps and can run at once; the build
phase read 45.9-50.6ms against 45.2-45.4ms, which is no gain and some loss.
The granularity is why: a batch is 4,096 rows spread over 64 bins, so each
task carries about 64 rows and the pool's per-task cost exceeds the work.

Taken with the two earlier negatives - fanning key evaluation and row
materialisation across the pool did nothing, and swapping the allocator moved
1ms - the build's 45ms is now attributable by elimination rather than by
guess. It is not the inserts, not the key work, not allocation, and only about
15ms of it is hash-table size (44.4ms against 28.9ms when only key cardinality
varies). What remains is pulling and decoding the build side's own batches:
`next_batch` is called serially and does the zstd decompression, and nothing
tried so far has touched it.

That also explains why the aggregate's round-width fix helped the join and the
join-free query differently. Widening the round gave the PROBE more parallel
width; neither the build's decode nor the probe's serial gather moved, and
those are what the scaling curve is measuring.

The next thing worth trying is therefore overlap rather than more parallelism:
decode the next round while the current one is being processed, so the serial
decode leaves the critical path instead of being divided. If bigger work units
are wanted for the inserts as well, they should be accumulated across a round
of batches rather than dispatched per batch.

Overlapping the build's decode with its own work is slower too, and the number
that explains it also explains the three failures before it. Pulling the next
batch on a scoped thread while binning and inserting the current one read
55.5-58.2ms against 44.6-45.6ms. `std::thread::scope` spawns an OS thread per
batch, and at roughly twenty-five batches that is about 10ms - almost exactly
the regression.

The number underneath is that the build handles about twenty-five batches in
45ms: 1.8ms each. Every attempt so far has been a coordination scheme applied
at that granularity - fanning out key evaluation, fanning out row
materialisation, partitioned inserts, and now one-batch lookahead - and each
was defeated by its own overhead against a 1.8ms unit. There is no dominant
phase inside the build to attack; the cost is spread thinly across many small
units, which is why eliminating candidates one at a time kept finding nothing.

That rules out the whole family rather than another member of it. What is left
is coarser granularity - accumulate the build side and dispatch ONE parallel
pass over the partitions instead of twenty-five - or making the per-row work
itself cheaper, of which the measured part is the hash table: 44.4ms against
28.9ms when only key cardinality varies, everything else held fixed.

A prefetching decorator around `BatchStream` was considered and rejected before
measuring. The trait also carries synchronous memory planning -
`retained_bytes` and `next_batch_memory_upper_bound(budget)` - which the
executor uses to decide whether it can afford a pull. Moving the inner stream
onto a worker leaves those unanswerable, and guessing a memory bound is how a
query OOMs instead of spilling.

The batch size is the largest lever found, and it is one constant. Executor
batches target 4,096 rows; ClickHouse's `max_block_size` defaults to 65,536.
Raising ours to 65,536 measured 135-136ms against 151-159ms on the join and
23ms against 25-26ms on the join-free group-by - 11-14% and 8-12% - which is
more than every hand-written change in this program put together.

It also explains the failures that preceded it. The build handles about
twenty-five batches in 45ms, so a unit is 1.8ms, and four separate coordination
schemes were each defeated by their own overhead against that unit. The units
were not small because the work was small; they were small because the constant
said so.

It does not ship as a constant. Two spill tests fail at 65,536 AND at 16,384,
so the exposure is not the size: a query with a tight ceiling asks for one
batch, is quoted 2.1MB against a 1MB limit, and fails on the first pull instead
of receiving a smaller batch. The storage scan already does the right thing -
`planned_batch_rows` caps the target by what the budget affords - but the
join's own output batching treats `DEFAULT_BATCH_ROWS` as a hard size and holds
sixteen times more when the constant grows.

So the work is to make the remaining producers size to the budget the way the
scan already does, after which the constant can rise. That is also what the
`BatchStream` contract already asks for in words: a small ceiling is a reason
to produce a smaller batch, not to fail.

The batch-size win is downstream of the scan, not in it. Raising only the
scan's target - the one producer that already sizes to its budget - measured
153-156ms against 155ms on the join and 26-28ms against 26ms on the join-free
group-by. Nothing. The 11-14% from raising `DEFAULT_BATCH_ROWS` globally
therefore comes from the producers that BUFFER rows and emit a fixed count:
the join's output batching and the materialized-row paths, not from how much
storage hands over at once. The likely reason the scan cannot use a larger
target is that a segment's `block_rows` already bounds what a read yields, so
asking for more changes nothing; that is the next thing to verify.

Making those producers size to their budget was attempted and abandoned in the
same session. Three separate attempts each fixed one site and broke another -
`next_materialized_batch`, the cross-join producer, and top-k - because the
per-row figure has to come from the same function that reserves. Payload alone
reads about 33 bytes per row where `estimated_record_batch_bytes` charges 433
with column and validity overhead, so a cap computed from the wrong estimate
does not bind. Several operators assume a fixed batch size in their accounting,
and changing one at a time moves the failure rather than removing it.

So this is a deliberate slice rather than a patch: give the materialized
producers one shared budget-aware sizing helper that uses the reserving
function for its estimate, convert them together, and only then raise the
constant. It is worth the care - 11-14% is larger than every hand-written
change in this program combined - and it is worth NOT shipping half of it,
because the failure mode is a query with a tight ceiling failing on its first
pull instead of returning a smaller batch.

The batch-size win is per-batch fixed overhead, and it is blocked by
per-batch parallelism. Three measurements isolate it. Raising only the scan's
target changed nothing (153-156ms against 155ms). Raising rows in flight -
four batches per thread per round instead of one - changed nothing (152-157ms
against 156-159ms). Raising `DEFAULT_BATCH_ROWS` itself is worth 11-15%
(138-141ms against 156-157ms on the join, 23-24ms against 27ms on the
group-by). So the cost is not decode, not parallel width, and not rows in
flight; it is what every operator pays PER BATCH - a selection mask, a column
vector set-up, a round trip through the chain - and 4,096-row batches pay it
sixteen times as often as 65,536-row ones.

It cannot ship as the constant because the aggregate parallelises per batch. A
round gathers one batch per thread, so rows in flight scale with batch size:
at 65,536 the round holds sixteen times more and `agg_spill` exhausts its 24MB
budget. Holding rows per round constant instead leaves one batch per round,
which is no parallel width at all. Every value tried fails - 65,536, 16,384,
12,288 and 8,192 alike - so this is the shape of the coupling, not a threshold.

The change that unblocks it is within-batch parallelism: split ONE batch's rows
into chunks across the pool instead of giving each thread a whole batch. Rows
in flight then stay bounded by one batch while width stays at the pool size,
and the batch target is free to rise. That is also the morsel-driven shape the
experiment programme kept modelling in scheduling policies (e17, e47) without
applying to the engine itself, where the execution model is bulk-synchronous
rounds.

Two smaller pieces landed on the way and are worth keeping when that work
starts: producers now size to the budget (`affordable_batch_rows`, whose per-row
figure must come from the same function that reserves - payload reads 33 bytes
where the batch estimate charges 433), and the spilling join's serving loops
need a smaller target than the rest because they charge their buffer as it
grows and cannot stop short of the ceiling.

Within-batch parallelism is a prerequisite with no standalone gain, and the
batch-size raise is blocked by a spill defect rather than by design. Chunking
the aggregate's work by ROW RANGE instead of by batch - so parallel width comes
from the pool rather than from how many batches a round holds - measured 27ms
against 26-28ms and 153-158ms against 155-156ms. Nothing, which is what it
should be: at 4,096 rows a round already holds sixteen batches, so width was
never short. It only matters once batches are large, and it was reverted rather
than carried as complexity with no measurement behind it.

Raising the batch target then failed on `agg_spill` with a figure that did not
move: 25,165,788 bytes used of a 25,165,824 limit, 160 requested, identical at
8,192, 12,288, 16,384 and 65,536. Invariance is the evidence. If the batch size
were the cost the number would track it; landing on the same terminal state
every time points at something reserved and not released once batches exceed
4,096 rows. Bounding the round by rows produced it, taking an eighth of the
budget for the scan produced it, and it predates the chunking change.

So the 11-15% is blocked by a latent defect in aggregate spill accounting, not
by the design questions this program has been circling. Recorded as its own
issue with a one-line reproduction, because a query that aggregates under a
tight ceiling is presumably exposed today at whatever batch size its data
produces - which makes it a correctness matter first and a performance blocker
second.

The thread sweeps measured less than they claimed, and the scan runs on its own
pool. `projected_scan_pool` sizes itself from `available_parallelism` and is
independent of `RAYON_NUM_THREADS`, so every sweep in this program held the
scan at full width while varying only the aggregation and join pool. The
figures that followed - q8 "44% serial", q3 "26% serial", and the extrapolation
that perfect scaling would put q3 ahead of ClickHouse - describe the non-scan
portion of those queries, not the queries. They should not be quoted as
whole-query serial fractions.

What the re-measurement does still show, on the same footing as before and so
comparable with itself: at the raised batch target q8 scales 313ms to 139ms
(2.25x, up from 1.96x), q3 71ms to 22ms (3.23x), and q5 55ms to 31ms (1.77x)
with nothing gained past four threads. q5 is also the query furthest behind
ClickHouse at 0.17x, and it is scan-and-filter heavy, which is consistent with
its remaining cost sitting where these sweeps cannot see it.

Two candidate explanations were checked and rejected. Segment pruning does not
cap q5's width: `date_days = (id * 7) % 1825` scatters dates across every
segment, so a one-year filter prunes none of them. And date-part extraction is
not the cost: q5 answers in 30ms at 2M rows while the same shape grouped on the
raw temporal column takes 142ms - a comparison that isolates group cardinality
rather than function cost, and is recorded here as confounded rather than as
evidence.

The open question this leaves is oversubscription. Two pools each sized to the
full core count can put thirty-two runnable threads on sixteen cores whenever
aggregation runs while scans are in flight, which is the ordinary case. Whether
that costs anything is unmeasured; it is the next thing to test, and it needs a
sweep that varies BOTH pools rather than one.

### Quarantined keyed tables auto-resync; keyless quarantine stays manual

Under `binlog_row_metadata=MINIMAL` — MySQL's own default — a CDC stream
that falls more than one hidden ALTER behind receives row images that
genuinely cannot be placed against the freshly probed schema: intermediate
widths are ambiguous by type alone, and guessing would corrupt column
identity. The decoder quarantines the table (`needs_resync`), which used to
wait for an operator, freezing that table's replication indefinitely.

The supervisor now recopies the first quarantined KEYED table after each
cycle, through the same flow as the operator resync endpoint (same job
claim, same snapshot fence, same completion bookkeeping), behind a
five-minute per-table cooldown recorded only for attempts actually started.
Two deliberate boundaries: keyless tables are excluded, because their
quarantine belongs to the database's `keyless_policy`, where an operator may
have explicitly chosen manual remediation; and a table's dead-letter rows
are purged only after the recopy's state transition succeeds, because a
failed transition means the problem still stands and the DLQ contract is
that nothing drops silently.

### Writes land in Pintail-owned local databases, never in a replica

Pintail gains a second database kind - `local`, owned by Pintail itself and
accepting DDL and DML over the same wire and HTTP surfaces
(`docs/design/writable-mode.md`, issue #7). Replicated databases keep the
read-only rejection for every mutating statement. This narrows GOAL.md's
original decision 6, which promised a read-only wire outright.

The boundary is load-bearing rather than stylistic, because two existing
mechanisms would destroy a row written into a replicated table without
leaving a trace. `reset_for_resnapshot` empties the WAL and installs a fresh
manifest, and the supervisor's auto-resync now calls it unattended whenever
MINIMAL-metadata drift quarantines a keyed table, so a locally written row
would vanish at the next drift repair with no dead letter and no operator
action. Merge-on-read then resolves by highest version, and a local write has
no legitimate binlog version to claim: a low one is invisible, a high one
loses to the next genuine CDC update. Beyond the mechanics, the differential
contract - the oracle, the e2e gate, byte-exactness against MySQL - rests on
Pintail's answer for replicated data being MySQL's answer, and rows MySQL has
never seen make that unfalsifiable.

Adopting an existing analytical engine for the writable side was weighed and
refused on semantics, not on the from-scratch rule. ClickHouse's PRIMARY KEY
is a sparse index rather than a constraint, its deduplication collapses rows
asynchronously at merge time (which is why the benchmark harness reads it
through `FINAL` to get merge-on-read correctness), and its UPDATE/DELETE are
part-rewriting mutations - the opposite of the synchronous 1062, the
new-version replacement row, and the immediate tombstone this design
specifies. A second engine would also mean two dialects answering the same
SQL differently, with no test in either gate covering the seam. The expensive
half of a writable engine is already built here: WAL commit records and
recovery, versioned rows with tombstones, merge-on-read by version, and
pinned reader snapshots. What remains is binder and mutation work over a
MySQL parser the project already owns.

Delivery stops after phase 2 (`CREATE TABLE`, `INSERT`, primary-key
uniqueness) until someone asks for more: UPDATE, DELETE, and explicit
transactions stay specified but unbuilt, so every future SQL change carries
the smallest write surface that satisfies the ask. Cross-database joins - a
local table joined against a replicated one - are DEFERRED rather than
refused. The wire builds a single-database catalog per query today, so they
do not work; nothing in this design forecloses them, and a later phase may
add them if local databases turn out to be worth joining.

### Result sets are encoded in memory and bounded, not streamed

Considered for the hardening pass that added the connection and
prepared-statement ceilings (2026-09-05): the wire server builds a second,
wire-ready copy of every result after execution has released the query's
memory tracker, and streaming rows to the socket as they are encoded would
remove that copy. Refused, on the measurement rather than on principle.
Session state at the default ceilings is tens of megabytes
(`tests/load/results-sessions.md`), and the encoded copy is already bounded
by the per-query memory ceiling. (It was also held to a 10,000-row cap
until 2026-09-10, which the wire applied by cutting the result short: a
MySQL client has no way to see that a result stopped, so a 43,000-row
report read as a complete 10,000-row one. The wire now carries the whole
result, and an operator-set `PINTAIL_MAX_RESULT_ROWS` refuses a result
that reaches it rather than truncating it.) Streaming would trade that bounded copy for an unbounded hold: the
socket write moves inside the execution window, so a slow client reading a
large result keeps the query's admission permit and its memory for the
length of the read, converting its network into occupied engine capacity -
the very thing admission exists to prevent - and it would also change the
error contract mid-result, since `MySQL` cannot raise an error after the
first row without breaking the stream. Revisit only if a measurement shows
encoding, not execution, as the dominant term in a real workload.

### The secondary-UNIQUE read policy applies only where a collision can exist

Found in production (2026-09-05): a one-row `COUNT(DISTINCT)` over a large
CDC-mirrored table failed with the query memory limit, refused on a 184-byte
reservation with the ceiling filled to within 46 bytes. The table carried a
secondary UNIQUE key, and the wire engine enabled the unique read policy for
every such table. That policy hides the lower-versioned side of a unique-value
collision, which it can only find by seeing every projected row, so the scan
behind it materializes the whole projection under the query ceiling - the
memory pattern is the projection growing row by row until one no longer fits.

The policy exists for polling: a hard delete stays visible until the next
reconciliation, and the source may reuse the unique value in a new row before
then. Native CDC replays the delete before the reinsert, so the collision it
guards against cannot arise there. The engine now enables the policy only for
polling databases and for CDC tables flagged `requires_reconciliation`; every
other table streams. The materializing fallback stays for those tables and is
recorded as a limitation; the streaming answer - a collision set kept by the
poll cycle that already computes it, filtered during the scan - is the next
step if a polled table outgrows its ceiling.

### A restart repairs what it interrupted, and nothing else

Found in the field (2026-09-05): a one-table resync, interrupted by a restart,
came back as a snapshot of every table in the database. The walk set every
table it finished to pending, held the database's job slot so no binlog
applied for the duration, re-read the whole source to skip chunks it already
held, and failed on a live table it had no business touching - which failed
the job and marked every table error. The trigger underneath was a `VIRTUAL`
generated column the probe had dropped: `MySQL` writes those into row images,
so the table's events were one column wider than its schema and the automatic
resync recopied it, with the same schema, every five minutes.

Four rules replace the guesswork. The table state describes the walk, not the
copy, so a `copy_complete` marker follows the copy itself: set when a copy or
resync reaches its end, cleared when one begins or the table is flagged. On
boot, a database that already handed off hands every marked table straight
back to its live state, quarantines only the unmarked table that was mid-copy,
and resumes it as the one-table resync it was; a snapshot asked of such a
database copies only unmarked tables and leaves the rest live. A resumed
table advances past its journaled chunks by their upper keys and never asks
the source for them again. And one table failing to copy flags that table and
lets the run finish, because a job that fails on one table and marks every
other one error is the outage, not the repair.

Which servers keep the column was settled by the compatibility matrix rather
than by documentation: a virtual column on `MySQL` 5.7, `MySQL` 8 under FULL
and MINIMAL metadata, and `MariaDB` 11, updated and inserted mid-stream on
each. `MySQL` carries the computed value in every image. `MariaDB` writes it
into INSERT images but reads NULL after an UPDATE, so a replica cannot keep it
current and the probe skips it there. That skip is exactly the shape that
looped in production - a schema narrower than the row image, under metadata
that names nothing - so the probe now records each column's source position
and the declared column count, and the decoder places image values by
position, ignoring positions the schema skips. Each image is also read by
its own column bitmap, since `MariaDB` omits the virtual column from some
images and not others within one stream.


### Polling reconciliation repairs values as well as missing keys

The recovery suite (2026-09-05) exposed two blind spots. An ADD COLUMN
between polling passes left the stored projection valid but incomplete, so
row checksums never saw the new column. A cursor that stayed unchanged or
moved backwards left updated values below the inclusive boundary forever;
the scheduled missing-key sweep could not repair them.

At scheduled reconciliation, the supervisor now probes the source schema,
stabilizes column identities against the previous schema, and flags changed
column layouts for the existing table resnapshot policy. Quarantined tables
are excluded from polling so an unrepaired keyless table under the default
policy cannot block healthy tables. The polling engine
also reads all cursor-table values during reconciliation, using the existing
no-op and soft-delete handling, before removing missing keys. Ordinary cursor
passes retain the inclusive boundary. This extends GOAL §9's delete-only
reconciler: exact eventual convergence requires repairing values even when
an application does not maintain its cursor monotonically.

The cost is a source probe at reconciliation cadence and a full projected
row scan for cursor tables at that cadence. This path currently materializes
source rows and the replica's current rows in memory. The default interval
remains unchanged; the suite uses five seconds and observes completed passes.


### An interrupted copy retains its authorization to finish

The source-outage recovery test (2026-09-05) found CDC reconnecting at the
position captured by a failed resnapshot while a reset table remained empty.
The failed internal snapshot now flags unfinished tables immediately, making
them unavailable for ordinary CDC until the existing repair path recopies them.

Readiness and pending work are separate facts. `copy_complete` says whether
a baseline is valid; metadata migration 21 adds `copy_pending` to remember
that a table or database resnapshot has actually begun. Entering copy work sets it, successful table completion clears it, and
a failed handoff re-arms it atomically. Errors retain that intent across
restarts. Names absent from the latest successful probe are excluded from
automatic scheduling so an orphan cannot hold up other pending copies. This permits an interrupted keyless copy to resume under the default
quarantine policy without authorizing repair of later ambiguous keyless
mutations. Those still require their configured policy after the copy finishes.
Pending copies take priority over new drift repairs and retry at supervisor
cadence; completed copies that later drift retain the existing cooldown.

### Memory pressure cancellation includes a release grace period

The server samples resident memory once per second and requests cooperative
cancellation of the largest running query by tracked operator reservations
when resident memory reaches 90% of the detected container/host ceiling, or
tracked query memory reaches 90% of its configured nonzero budget. HTTP and
wire executions use the same registry. Nested trackers sharing a cancellation
handle sum their own reservations; worker estimates already charged by their
parent do not count twice. Query completion releases its reservations and weak
registry entries do not keep completed queries alive. Already-cancelled queries
are skipped on later samples. After a cancellation the server keeps sampling
but waits five seconds before selecting another victim, across both pressure
triggers. A transient low reading does not shorten this grace period. Empty
samples do not delay the first cancellation. Sustained pressure may still
cancel another query after each grace period; this bounds the rate rather
than promising that allocator RSS falls immediately.

This complements admission and spilling. It does not forcibly terminate a
thread, and cannot promise survival of a sudden allocation spike between
samples. Victim size is tracked operator memory, not per-query RSS: allocator,
source snapshot, and response-buffer allocations are not attributed by this
registry. Unknown process limits disable the resident-memory trigger; a zero
query budget disables only the tracked-budget trigger. Cancellation diagnostics
record byte counts without SQL or client credentials.

### Release optimization and measured profile guidance

Release builds explicitly use optimization level 3, Thin LTO and one codegen
unit. Line tables remain available for profiling and production backtraces.
Panic unwinding and portable CPU targeting are preserved. Cargo already used
level 3 before this change; the new optimization choices are LTO and codegen
unit count. The instruction workload supplies before/after evidence instead
of assuming a percentage gain. Profile-guided optimization remains opt-in
until that evidence supports enabling it for a published build.

The production Docker compiler is aligned to rustc 1.97.1, the pinned Linux
instruction-measurement compiler. `PINTAIL_PGO=1` selects instrument/train/merge/
rebuild during the Docker build; the default is 0. Profiling tools and training
data never enter the runtime image. The four-query executor training workload
has an independent result oracle and produces a separate PGO binary; it is not
representative evidence for replication, networking or all SQL workloads.

The recovery gate builds its engine under a `recovery` profile: `dev` with
optimization level 2, so debug assertions, overflow checks and the fault
points stay on while the comparisons and scans run optimized. Measured on
the full 38-scenario suite on the same host: 24.0 minutes with the debug
binary, 12.6 minutes under the profile, identical verdict (692 PASS, 3
WARN, 0 FAIL). The profile exists only for that gate; unit tests keep
`dev` and releases keep `release`.

### Reserved admission for conservatively bounded queries

Query admission keeps the configured process-wide total. Limits below four
reserve no slots; limits four through seven reserve one; larger limits reserve
two. General work cannot consume the reserve. Eligible short work prefers the
reserve and may borrow general capacity. Slots return on errors and unwinding;
waiters of both classes wake when capacity returns. A zero limit remains
unbounded. The general-work ceiling is therefore lower by the reserved count.

The first cost estimate combines syntax with the actual pinned replica. SQL
up to 8 KiB with at most 128 simple expressions may qualify. Functions, joins,
CTEs, subqueries, grouping and unknown expression kinds do not qualify. The
whole cached database must contain at most 16 tables, 128 columns and 1,024
physical input rows (including WAL/memtable rows, old versions and tombstones),
with at most 128 stamped files totaling 4 MiB. The cache must still match its
on-disk stamp. The exact pinned copy that passed those checks executes; cold
or stale copies load only after acquiring general capacity. A small LIMIT
alone cannot turn a large scan into reserved work.

This deliberately leaves many fast queries in the general pool, including
point lookups on large tables and aggregates. It is an initial admission cost
estimate, not a duration promise: disk latency, compression and contention
still matter. Broader planner estimates can extend eligibility without
changing the two-pool admission contract. The shared total applies equally
to HTTP and wire requests.

The replica stamp's metadata half is a signature of the rows a load reads,
not the store's file stamp (2026-09-06, issue #34). Every authenticated
request writes to the metadata store - a user session's audit record after
the query, an API key's last-used touch before it - and the store's file and
WAL stamps moved with each, so a warm replica was judged stale on every
request and an otherwise eligible short query fell back to general
admission, which is the queue the reserve exists to avoid. The stamp now
records the files only to know when the signature must be re-read;
equality is the signature's, computed over the database row, its table rows
and their schema history minus the bookkeeping columns (`updated_at`,
`rows_synced`, `last_reconcile_at`, `last_error`, the encrypted DSN). A
schema generation, a table state change, a mode change or a reprobe moves
it; audit, sessions, API keys, settings and other databases cannot. The
reserved path's 4 MiB size cap likewise counts the tables' files alone: the
metadata store grows with the deployment's history and says nothing about
what this replica's queries read. A store that cannot be read falls back to
hashing the files, which is the old behaviour.

### Background compaction cannot outlive its writer generation

A table keeps its writer lock until its background merge thread has ended.
A detached thread without the lock could rename a temporary segment while the
next writer swept orphans, making a reopen fail intermittently. Resnapshot ends
and discards pending work before resetting the WAL or reclaiming input files;
otherwise a ready result could republish pre-reset rows into the new manifest.
Completed unpublished output files remain orphans for the next open to sweep.

Closing a table waited for its merge at first, and with it every other table
of the database, for minutes where a large one was folded. In the server, which
keeps the lock of every table it wrote, a merge now goes on under that lock
when its writer closes. The next writer takes both over: it spares the files
the merge is writing, starts no other merge beside it, and publishes it once it
has ended. Where the lock goes with the writer, closing still waits. Whoever
removes, replaces or renames a table's directory asks its merge to stop and
waits for that first.

### Aggregate rounds run as row-range morsels, in waves the ceiling can hold

A parallel aggregate round handed each worker one whole batch, so its
width was the number of batches it held: a round cut short by the memory
ceiling, the last round of a scan, or a table of two batches ran on two
threads of a ten-thread pool. The general, fused-join and two-pass paths
now cut a round's batches into row-range morsels - two per pool thread,
never below 4,096 rows, equal cuts rather than a target and a remainder -
and the pool takes them dynamically. This is the within-batch parallelism
the batch-size entry above named as the change that decouples rows in
flight from width, applied to the engine rather than modelled in the
experiment programme.

The first thing the measurement harness found was not scheduling. A plain
GROUP BY over ten 1M-row segments asked 1.28 GB on its first pull under
the shipped ceiling and failed. Most of that figure was capacity, not
data: `Vec::split_off` leaves the head holding the whole original
allocation, so a segment sliced into sixteen 64K-row batches retained one
prefix per batch at the full chunk's capacity - 118 MB for 16 MB of data on
a two-column segment. The prefix is now shrunk to its rows and the adopted
string column is pre-sized from its arena offsets. This is most of G1 in
the hardening todo; what remains of it is below.

Two bounds then changed shape. The fused join reserved a per-probe-row
figure for every row of a round (776 bytes each), which refused a
ten-thread round of 64K-row batches under the shipped ceiling for an
eight-group query; its groups are fixed by the build side, so the bound is
now per morsel and per plan group, and the morsel count bends to a quarter
of the ceiling when the plan is wide. The general path reserved the
pessimistic every-row-is-a-group bound for a whole round at once: a 64 MiB
query whose scan already held 21 MB of ready batches asked 55 MB for one
round and failed. It now runs its morsels in waves whose bound fits half
the ceiling (never below a thousand rows' worth, never to the brim); sized
to the spill pressure line instead it spilled a fifty-group map once per
wave and took 31 s where half the ceiling takes 0.8 s with no spill. The
spill suite's run-count thresholds moved with it: the same ceilings spill
a quarter as often, and the descriptor bound it proves is unchanged.

Measured in-process on a ten-million-row, four-column table with ten
threads and the settled memo off, minimum of seven runs, two rounds
interleaved with the previous build (`crates/pintail-exec/tests/morsel_bench.rs`,
e66): an expression-keyed GROUP BY 412/404 to 262/277 ms; a 200K-group
GROUP BY 7.5/7.7 to 5.5/5.7 s; the fused join from a memory failure to
85/84 ms; the int-and-text keyed GROUP BY within noise (496/493 against
525/517 at four morsels per thread, 422 at two, which is why two). On a
150K-row table, where a round holds two or three batches, the general
paths halve: 11.4 to 8.2, 9.7 to 4.2 and 136 to 97 ms, the fused join 3.4
to 1.9 ms, the two-pass int key 3.7 to 3.0 ms. The two-pass paths at ten
million rows are unchanged within noise.

What remains. The scan still adopts every prefetched segment at once and
the store's per-chunk budget bounds that decode to the whole remaining
ceiling, so ten scan threads over compaction-sized segments hand the
aggregate a budget the scan has mostly spent; the row-range morsel for the
scan is a segment slice, and the filtered decode path takes whole segments
today. And ceilings below about three scan batches (12 MiB on the spill
suite's corpus) still fail on a 728-byte reserve with an empty group map -
the knife-edge the sweep starts above - because the scan's ready batches
already hold the budget before the first group lands; a wave rule cannot
help there.

### Recovery is tested by generated sequences, shrunk on failure

The crash fuzz kills a fixed write loop at a random moment; nothing
generated the shape of a run. `crates/pintail-store/tests/recovery_sequences.rs`
draws random sequences of versioned inserts, updates and tombstones over a
dozen keys, flushes, compactions, reclaims, checkpoints, ADD COLUMN,
at-least-once replays of the recent tail, and one process abort, and checks
the table against an in-memory model after the crash, after replaying the
tail into the restarted table, after the rest of the sequence, and after a
clean reopen. Every acknowledged op is durable under `WalSync::Always`, so
the recovered table must equal the model after the last acknowledged op,
or one op later when a `failpoints` build aborts inside a WAL write. A
failing sequence is delta-debugged to the shortest sub-sequence that still
fails and reported one op per line for replay. The harness was checked by
injecting a fault that ingested tombstones as live rows: found on the
first seed and shrunk from 48 ops to two.

### The scan's work unit is a segment slice, not a segment

A prefetch round handed each scan thread one whole segment and the store
bounded that decode only by the whole remaining query ceiling, so ten scan
threads over compaction-sized segments (up to four million rows) either
held most of the ceiling or, when they could not, halved their width to two
or three - the scan lost parallelism exactly on large tables, and the
operators above it started with a budget the scan had spent. This was the
rest of hardening item G1 after the chunk-capacity fix.

A direct segment wholly inside the scanned key range is now cut into
block-aligned slices of 131,072 rows - the executor's largest pass-through
batch, so a slice becomes one batch - and the slices are the store's work
units: a round decodes up to four per scan thread in parallel, each within
its share of the budget, halving the count on a memory refusal and falling
to block-sized rows for a single slice that still does not fit. Width comes
from the pool and the rows in flight are bounded by width times a slice,
whatever the segment size. The filter-first path decodes a slice's
predicate columns for its range alone, offsets the selector's survivors by
the slice start, and reads only those rows; segments only partly inside the
range, merge parts and memtable cursors are untouched. A sliced segment
still counts once in the scan statistics. The executor asks a round for
half of the remaining ceiling, not all of it, and under 64 MiB for one slice
at a time, which is what the store did for whole segments before.

Measured on the morsel harness (ten million rows in 1M-row segments, ten
threads, memo off, two interleaved rounds, minimum of five): the 200K-group
GROUP BY 4.97/4.77 to 4.85/4.47 s, the fused join within noise, and the
two-pass text key 98/95 to 106/107 ms, the one loss. That loss is the bound
working: the old scan retained all ten million rows from one pull under the
512 MiB ceiling and the aggregate then ran uninterrupted; the sliced scan
holds at most half the ceiling and takes two rounds, and between rounds the
scan and its consumer take turns. One slice per thread cost 27% on that
query; four per thread cost 13%. Overlapping the next round's decode with
the consumer would recover the rest and is the next scan change worth
making; the earlier objection to a prefetching decorator (it cannot answer
the memory-planning calls) does not apply to a prefetch that reserves its
round's budget before it starts.

The low-ceiling knife-edge is not the scan. A ceiling below 12 MiB on the
spill suite's corpus still fails on a 728-byte transient check with the
tracker at the brim, and with the scan held to half the budget and the
aggregate's round gather stopped at half as well, the site is the output
batch: the answer is thirty thousand groups, about six megabytes, and a
ceiling of six to ten megabytes cannot hold the group map and its own
result at once. That is a ceiling smaller than the answer, not a defect,
and the spill sweep's 12 MiB floor stands.

### A segment reader skips the blocks it will not decode

The block readers used to load every block payload in file order and
checksum it before asking whether the block was wanted, for every column
in the segment. Narrow reads over wide tables therefore cost the whole
segment: a key lookup on a table with large text columns read hundreds of
megabytes to return ten rows. A block whose fate is known before the read
(a column the projection does not name, a block no requested range or row
touches, a user column in the row-header pass) is now skipped with a seek
after its length prefix and its leading row count are read, so the column
walk still checks row counts against the key column's and stays aligned.
The consequence accepted is that a skipped payload is not checksummed on
that read; block checksums guard what a scan decodes, and a later scan that
decodes the block verifies it. The footer verification at open is
unchanged. The same audit closed two more readers of more than they
needed: the row-header pass now seeks by the footer's column directory and
sparse key index to the run of key, version and tombstone blocks a range
touches (strictly bounded when the segment holds one row per key,
inclusively when it retains versions) and reserves memory for that run,
not the segment; and merge-on-read seeks each overlapping segment's header
stream to the range's lower bound and stops the merge at the upper bound
rather than draining every segment to its end.

### A table mid-copy is not ready, not empty

A table's store is complete once its snapshot finishes and stays complete
through replication, a flagged resync it has not started, and local
writes. While a snapshot or resnapshot is running, or after a first copy
failed part-way, the store is empty or partial, and the engine used to
answer from it: a report joining a table that was being resnapshotted came
back short, with no error, and the application acted on it. The replica
now marks such tables from the metadata store's copy state (`copy_complete`,
with the `snapshotting`, `error` and `pending` states as the incomplete
ones), keeps them in the catalog so `SHOW TABLES` and `information_schema`
still list them, and refuses to open a scan of them with a not-ready error
that names the table. The HTTP surface answers 503 and the wire surface an
error a client retries, the same classes the replica's own not-ready
states already used. The other tables of the database keep answering. The
alternative, dropping the table from the catalog, would have turned the
condition into "unknown table", which a client cannot tell from a typo.

The queue wait of the concurrency bound is configurable for the same
incident's other half: a burst of short reports met a two-second wait and a
fourteen-slot general pool and was refused with 1040 rather than queued.
Raising the ceiling is one answer; waiting longer is the other, and the
operator now has both.

### A segment the memtable overlaps is decoded directly, with a mask

Scan parts used to be direct only when no memtable row fell inside the
segment's key range; one did, and the whole segment went through the
row-wise merge, which decodes keys, versions and tombstones as cells and
materializes values row by row at roughly 0.2 to 0.9 microseconds a row.
Under live replication that is the normal state of every table that
receives updates, for as long as the memtable takes to reach its flush
size. The measured effect on a 300K-row segment: a count 0.7 ms direct,
52 ms merged; block-level refinement did not help because scattered
updates touch every block.

An `Overlay` part now serves such a segment through the direct path. The
executor names the user column that carries the table's single integer
key (from the catalog's key definition, never inferred); the slice decodes
that column as one more filter-first predicate column, the rows whose key
the memtable holds (updated or deleted) are cut out of the surviving ranges
after the caller's own predicate ranges are coalesced, so a bridged gap
can never resurrect a superseded row, and the memtable's live rows in the
slice's key span follow as their own chunk. A slice that does not fit its
memory allowance is halved at a block boundary rather than decoded
unmasked; a single block that does not fit is an honest memory error.

Two guards keep it exact. The mask takes the memtable's row as the winner
without comparing versions, so the part is chosen only when every memtable
row in the segment's span carries a version at least the segment's
maximum; a stale replay keeps the merge, which compares. And the memtable's
live rows are placed among the segment's rows by key, so the stream stays
in key order: a `GROUP BY` or `DISTINCT` over a collated column shows the
row the source would show first, and reconciliation could walk the stream
by key. The overlay stays opt-in through `enable_memtable_overlay`; the
executor names the key column, reconciliation keeps the merge. Composite,
text and binary keys, segments only partly inside the scanned range, and
segments retaining versions fall back to the merge.

### A table rename is followed, not resnapshotted

`RENAME TABLE` used to quarantine the table for a resync: the store
directory's name derives from the table name, so the rename was treated as
a safe recopy boundary, and the new name was adopted by the next probe as a
table the source had added. On a large table that is hours of copying for
a change that touched no row. The rename is now applied at its binlog
position: the metadata store renames the table row and every row keyed by
the name in one transaction (foreign keys deferred to commit), the live
writer moves its directory with the WAL and lock handles following (a
background compaction is collected first), the stream's routing table
takes the new name, the stored probe report is replaced by the one the
DDL handler already takes so the replica lists the new name at once, and
row events after the rename land in the same store. Metadata moves before
the directory, so a crash between the two leaves a row whose directory is
missing, which the restart sweep flags for resync, rather than a directory
no row names. Snapshots opened before the rename keep the old path and
fail their next read; the replica reloads on the directory change. A
rename into another schema leaves the mirror and is treated as a drop; a
rename onto a name already tracked quarantines the table as before.


### Dense group slots fold packed integer lanes directly

A single dictionary text key uses its collation-normalized intern ID as a
slot. Signed and unsigned integer keys also qualify when every selected,
non-NULL value in the window is in 0..1024; slot zero represents NULL.
Negative integers, larger integers, floats and booleans keep the existing
scatter path. A window is checked before any integer partial is updated.
Text keeps the existing 1024-distinct budget and dictionary translation.
When either domain exceeds its budget, the accumulated slots merge into
the partition maps and the complete pending window goes through scatter.

COUNT(*) and SUM over a packed integer column with a matching integer
result type resolve their column and lane once per batch. Workers update
the existing dense aggregate states with checked arithmetic; an all-NULL
SUM stays NULL. Other lanes use the existing state updates. Worker chunks
bound the number of partial slabs by the pool width. The persistent slab
reserves its slot and state bound, and temporary worker slabs reserve and
release their own bound. A worker reservation refusal returns to scatter;
map conversion releases the dense slab's reservation. The existing spill
writer and merge remain the only spill machinery. The separate no-transient-
floor streaming spill limitation (hardening G12) is not addressed here.

### Window spill retains one partition and restores row identity

Large window inputs use external sorts for each window's partition and order
keys. An input ordinal breaks equal-key ties and follows the row through each
window, then restores encounter order for the output. Small inputs keep the
in-memory evaluator. The spill path reuses that evaluator on one partition
at a time so RANGE peer groups, offsets, and whole-partition frames share the
same semantics. Output is served from an external sort in bounded batches.

A sliding-frame deque could retain less than a partition for bounded ROWS
frames, but would require separate evaluation logic for offsets and peer
groups. This implementation instead bounds the retained partition with the
query tracker and refuses a partition whose keys, state, and computed values
do not fit. It does not promise spilling within a single window partition.

### Collection aggregates spill unfinished elements

GROUP_CONCAT runs retain each element's original value and order keys.
Revival rebuilds DISTINCT identity from the original value and merges
fragments in run order; finish performs a stable element sort when the
aggregate has ORDER BY. JSON_ARRAYAGG retains rendered JSON fragments in
encounter order, including nulls.

Spilling a joined string would lose ordering information and would apply
group_concat_max_len to each partial result. Keeping elements instead
applies that byte truncation once, after all fragments are merged. The
merged state and finished value of one group must still fit in the query
budget; external storage within one collection value is not implemented.

### Correlated ON replays a bounded right side

The nested-loop fallback stages the right side, retaining an eighth of the
query ceiling before moving it to a replayable run. It reads the left side
in batches and evaluates candidates individually. Output has its own
resident prefix and spills to a run when necessary. The predicate memo is
reclaimed when less than half the budget remains, leaving space for the
next dependent inner execution.

Choosing a side by cardinality could reduce rereads for inner joins. Keeping
the left side as the probe instead preserves the existing encounter order
and the left, semi, anti, and scalar matching rules with one evaluation
loop. Side selection and multi-row probe tiles remain future optimizations.

### Oversized grace keys use a row-bounded replay

Hash repartitioning remains the first response when a grace partition does
not fit. At its depth bound, the join replays one build row at a time for
each probe, carrying the probe's match count through the complete file.
Output returns in chunks instead of accumulating a whole key's matches.

Splitting build rows by row-index hash and copying probes to every piece
would shrink each build map, but outer and anti joins would also need a
shared matched-probe ledger and scalar joins a shared cardinality check.
A row-bounded replay keeps these decisions in one place and avoids copying
probe files. For a single equal key its comparisons correspond to candidate
output pairs; a partition containing many colliding distinct keys can incur
quadratic comparison work. Each candidate pair and predicate must fit.

Reading the whole file once per probe made that comparison work an equal
amount of I/O, so the replay first reads the partition once and keeps what
a quarter of the ceiling affords, writing the rest to its own run. Each
probe then walks the resident rows in memory and continues into the tail
file where they stop, which preserves the file order every join kind's
match accounting depends on. A partition that fits entirely is never read
from disk again; one far larger than the ceiling still re-reads its tail.

### A spilled IN set holds the partitions it probes

The external membership index answered each probe by reopening its
partition file and streaming every value in it, under one process-wide
lock, so a scan probing a spilled set did one file read per row with no
parallelism. A partition is a 64th of a set that spilled at a quarter of
the ceiling, so its decoded form is bounded by construction: the first
probe on a partition keeps the values it read, and later probes on it
scan memory. Each partition has its own lock, so probes on different
partitions proceed together.

A resident budget of a quarter of the ceiling bounds the promotions, and
a partition that does not fit keeps answering from its file, so no answer
depends on a promotion having happened. Reading each partition into a
sorted vector and binary-searching it would cut the memory scan further,
but the ordering would have to agree with every mixed-type equality
coercion, which is the reason the file scan compares rather than seeks.

### Prepared membership owns external IN storage

Subquery resolution previously replaced every IN result with a literal
argument list before expression compilation. Large sets now become a
prepared membership node whose shared resource owns the temporary runs.
Small sets retain the literal-list representation, and existing integer
join-membership optimizations remain available. The runtime node is
installed after physical planning; frontend visitors only traverse its
operand, and persistent aggregate signatures decline to cache it.

The set spills at a quarter of its allowance. Integer and text keys route
set values and probes through the same hash partition; exact-decimal and
mixed-type comparisons share one partition and use the existing comparison
rules. Every probe scans one partition, retains one candidate, and checks
interruption while reading. Shared expression clones serialize probes so
they share the reserved comparison scratch. An explicitly collated operand
uses the same coercibility result as the in-memory IN expression.

A paged binary-search index could reduce repeated reads, but requires an
ordering consistent with every mixed-type equality coercion. Hash routing
with a conservative common partition closes the memory failure without
introducing a second equality definition. It can still perform quadratic
comparison work for skew or mixed types. Correlated sets use the same
storage switch for the current outer tuple; large disk sets are not memoized.

## Concurrent identical reads share one execution (2026-09-07)

Several requests for the same statement at the same moment used to mean
several executions producing identical rows. The first now executes and
the rest wait on it.

The design turns on refusing to be a cache. An entry lives only for the
duration of its execution and is removed when it settles, so no answer
outlives the moment it was produced and there is never stored data to
disagree with the store. What that buys is that correctness stops being a
question about schedules - when is an answer stale, what invalidates it,
what happens if an update lands between the read and the write - and
becomes a question about one struct: does the key name every input an
execution has?

The key names the loaded replica by a number taken fresh on each load,
the statement text, the row ceiling, and the four session settings an
execution reads. The alternative considered was finer invalidation:
tracking which columns a result depends on so an update to an unrelated
column does not disqualify a kept answer. That would keep answers across
changes rather than only across simultaneity, and it was measured to be
worth a great deal when nothing relevant changes. It was refused for two
reasons. It needs full before-images to decide relevance, and a source
running minimal row metadata does not supply them, so the tracking would
fall back to invalidating on every change - which is what keying on the
whole load already does, at none of the cost. And under continuous
ingest, membership changes disqualify even a `COUNT(*)`, so the case it
optimizes is a table nobody is writing to.

Failures are not shared. An execution that errors, is cancelled by its
own client, or panics wakes its waiters to execute independently, which
is exactly what they would have done without this mechanism. Sharing
errors would have saved repeated failing work and required deciding
whether a follower deserved a leader's interruption; the answer is that
it does not, and refusing to share failure removes the question.

A waiter never sleeps past its own deadline, so a client with a tight
`max_execution_time` is not held to a looser one, and it leaves at once when it
is killed, its client is gone or the server needs its memory. It keeps its
admission permit while waiting: releasing it would free a slot, but a request
that then had to execute for itself could be refused after already waiting,
which trades a latency win for a new way to fail.

Eligibility is a syntax gate over the parsed statement rather than the
bound plan, and it matches names rather than reasoning about position: a
column called `version` is refused sharing. Over-refusal costs an
opportunity; under-refusal would cost an answer.

### The dense join table lives inside `PartitionedBuild`, not beside it

The fused join-aggregate already built a throwaway direct-address table
for an integer build key in a narrow span: a local `(minimum, Vec<Option<&
bucket>>)` borrowing from the hash-partitioned build side, read for one
query and dropped. Extending that to the general hash-join probe
(`next_hash_join_batch`) meant holding the same kind of borrow alongside
the `PartitionedBuild` it borrows from, across calls - a self-referential
struct. The workspace forbids `unsafe_code` outright, and pulling in a
crate for self-referential types is not the one dependency exception this
repo carries, so neither of the usual ways to express that shape was
available.

The alternative taken: `PartitionedBuild` finalizes itself into the dense
form in place. Once every row is inserted and the build did not spill,
`finalize_dense` drains its hashed partitions into one flat
`Vec<Vec<Vec<Value>>>` plus a per-offset index into it, when the keys are
a plain integer set under `MAX_DENSE_SPAN` (4M slots - wide enough for
real key ranges, capped so a sparse int column with two far-apart values
never allocates a table sized to their gap); `get` checks that index
first. Every reader of `get` - the general hash-join probe included -
gets the dense path for free, with no change to its own code, and no
reference crosses a struct boundary: the flat array is owned data, not a
borrow.

The fused join-aggregate keeps one thing of its own: which output group
each bucket's rows fold into, resolved once per distinct key right after
the dense table exists (not stored in `PartitionedBuild`, since only this
one caller needs it) so a probe row that hits the dense table needs no
further lookup. A further idea - splitting the probe into a pass that
resolves every row's dense offset before any of them fold into a group,
so the fold reads a stream of already-known offsets instead of resolving
one write at a time - measured slower on a 10M-row, 100K-key fixture
(`experiments/RESULTS.md` e85): the second pass's own allocation and
extra traversal cost more than the resolved offsets saved. Kept as a
single pass.

### A distinct bitmap grows with headroom rather than tracking its exact bound

`COUNT(DISTINCT)`'s bitset (`DistinctSeen::Bitmap`) is sized once a
group's integer keys pass a count threshold and their span fits a cap,
the same shape as the join's dense table. Unlike a join's build side,
though, this bitmap keeps receiving new keys after it exists - the
column's real range is rarely known up front, and a value can arrive at
any time that falls outside the window the bitmap was built with.

The first two shapes tried both tracked that window exactly and paid for
it on every out-of-window insert: demoting the bitmap back to a hash set
and immediately re-promoting it at the barely-wider span the very next
call, and (once that was replaced) reallocating the array to the exact
new bound each time. Both are the same failure in different clothes -
`experiments/RESULTS.md` e86 measured the first at 1.5-30x slower than
never bitmapping at all, on a column whose values arrive in roughly
ascending order and so keep exceeding the window by a small amount for a
long stretch. `Vec` and `HashSet` solved exactly this problem for their
own resizing decades ago: grow by more than what is needed right now, so
the added capacity absorbs many future insertions before another
reallocation is due. The bitmap now doubles the needed span (capped at
the same limit that gates promotion) and biases the extra room toward
whichever side just grew, turning a reallocation-per-insert into a
handful of reallocations for the whole column. A span that still would
not fit even at the minimum needed width demotes to the hash set for
good, matching the join table's own "correctness never depends on the
range guess" rule - the guess only ever costs performance, never an
exact answer.

### Join cost hints choose execution order without becoming correctness bounds

A connected join graph can have several legal next joins. Choosing the first
connected pair can multiply two dimensions before reaching the fact table.
The optimizer now compares the estimated intermediate work of connected pairs,
using catalog row counts and key coverage to recognize many-to-one shapes.
These estimates are separate from the conservative cardinality bounds used by
execution guards. They choose order and build side only: coercions, collations,
stale counts, or duplicate values can make a cost hint inaccurate without
removing a predicate, duplicate, or runtime check.

A completed resident composite hash build may also supply a complete integer
membership set to an unstarted scan through intervening inner joins. Absence
from that set proves that a row cannot match the final join; presence still
requires all key components and the residual predicate to match. Outer and
layout-changing boundaries stop propagation. Spilled or dense builds, unsupported
keys, and insufficient memory decline the optimization as a whole. The set and
its packed representation reserve memory before allocation; a partial set is
never used to reject rows.

### Keep packed columns packed until a surviving row needs a scalar

Hash probes used to expand a whole packed column when copying one scalar cell.
The row-copy and expression paths now read the requested cell, preserving nulls,
ENUM ordinals, and already-materialized decimal or temporal spelling. Pure
column projections move packed vectors and retain their selection mask; only a
repeated projection clones a column. Scan-only predicate inputs remain available
to storage filtering but are removed from the payload before an enclosing join.
This reduces copying without changing the storage predicate or its selected rows.

Literal date-interval expressions use the existing scalar evaluator during
constant folding. The resulting literal permits the existing scan-bound logic
to recognize date ranges. Unsupported or failing expressions retain runtime
evaluation; there is no separate calendar arithmetic implementation.

### A session variable a client sets blindly is implemented or ignored, never refused

Drivers announce themselves. A JDBC client sets `sql_select_limit` on connect,
a BI tool sets `div_precision_increment`, a pool sets `time_zone` — none of it
asked for by the person running the query, and none of it something they can
stop. Refusing one of those fails the connection over a setting the user never
chose and cannot remove: the driver sends what it always sends, gets an error,
and the session is unusable from the outside.

So a variable of that kind is either implemented with its real semantics or
accepted and ignored. `sql_select_limit` is the worked example. Refusing it
read as the honest answer — better to say no than to pretend — and it took a BI
client's connection out entirely, which no amount of honesty helps with. It is
implemented now, and the release gate's BI client stage is what caught the
regression.

Refusal stays right where a client asks for something deliberately and silence
would mislead it: a `sql_mode` that would change which rows come back, a
character set Pintail does not serve, an isolation level a read-only replica
cannot honour. The test is not how hard the variable is to support. It is
whether the client chose it, or its driver did.

### SQL character encoding is independent of the Unicode value carrier

Read parity requires byte-observing functions to see a string's declared
encoding. Keep the storage and execution carrier as Unicode and capture
encoding in bound expression operations: decode introduced bytes, normalize
text to its repertoire, and encode at byte consumers. A direct byte consumer
of an introduced literal can preserve ill-formed bytes without inventing a
Unicode value. Query sharing includes connection encoding.

This extends the read layer to explicit Unicode encoding conversions without
claiming the deferred full collation/coercibility matrix, changing storage
formats, or enabling unimplemented client and result protocol encodings.

### Upstream replay files start from the same oracle server state

A fresh fixture database does not isolate changes to global variables or grant
tables. Some upstream files delete login accounts, leaving later files unable
to establish their oracle connections; counting those as unsupported setup
conceals comparisons. Local replay snapshots the disposable oracle's startup
globals and grant tables, then restores them after every file, including before
a retry. Grant snapshots remain temporary tables on the supervisor connection.
A failed restoration aborts the run. Statement selection, comparison rules and
within-file effects stay unchanged.

### Grouped windows without ordering use a reproducible traversal

An order-sensitive window without `ORDER BY` reuses the final query ordering when
that ordering consists entirely of group keys. Otherwise it receives grouped
rows in ascending group-key order, with NULL keys first. Remaining group keys
settle ties, and each key retains its declared collation and NULL placement. This
avoids assigning row numbers or cumulative frames according to hash-table bucket
order. The sort runs after aggregation and HAVING, and only when a window leaves
its order unspecified. Explicit window ordering remains authoritative.

This is a deterministic execution choice, not an additional SQL ordering
guarantee. Queries that require a particular numbering or frame must declare
`ORDER BY` inside the window. The cost is sorting the surviving groups, using the
existing memory and spill controls.

For ungrouped queries whose windows all omit ordering, an explicit `ROWS`
aggregate or value frame may reuse a final sort made entirely of source columns.
Whole-partition default frames keep their original peer semantics, and an
explicitly ordered window prevents this choice. Queries requiring a particular
frame sequence still need to put that ordering inside `OVER`.

### Moving variance can use inverse updates when precision mode is disabled

`windowing_use_high_precision` defaults to ON. With it OFF, variance and standard
deviation over bounded `ROWS` frames maintain first and second moments relative
to the first non-NULL value. Expired values are subtracted and incoming values
added; an empty frame resets the reference. Population and sample denominators
remain distinct, and undersized sample frames return NULL.

The setting is captured when a window is compiled and participates in the shared
query key. Default whole-partition and cumulative frames keep their existing
calculation. This makes the precision/performance choice explicit instead of
silently changing the final floating-point digits for every connection.

### Regex line assertions preserve the original match spans

Line-sensitive regular expressions use ordered finite-state execution with
explicit SQL line assertions. A dollar assertion can match before the final line
terminator, a strict end assertion cannot, and a multiline start does not create
a new line after the input's final terminator. Match spans and capture slots
continue to refer to the input, including when a replacement expands captures.
Patterns that do not need these assertions keep the existing fast matcher.
Line-sensitive patterns also retain a fast representation for single-line input,
where the assertions agree.

Each compiled representation is capped at 1 MiB; line-sensitive patterns reserve
the combined ceiling for both representations. Capture-state workspace is estimated
from the automaton before matching and capped at 4 MiB; each evaluation charges
that workspace separately from the retained compiled program. Execution tracks
visited states at each input offset and does not use recursive backtracking.

### Latin2 read and connection encoding

Latin2 values retain their single-byte encoding through byte functions, local
storage and wire results. The general and binary profiles use encoded weights
with PAD SPACE semantics; case conversion uses fixed-width byte maps rather
than Unicode expansions. The full byte mapping and general weights were checked
against the live oracle. Other Latin2 collation variants remain outside these
profiles.

### Thai encoded weights

TIS620 conversion distinguishes unassigned byte codes, rendered as replacement
characters, from Unicode characters that cannot be encoded, replaced by `?`.
Introduced literals retain their original bytes for byte functions. The Thai
comparison profile reorders leading vowels and carries positional tone weights
in a fixed-width suffix, with wrapping byte positions and PAD SPACE comparison.
The key builder scans once, including inputs with repeated marks. All non-NUL
byte pairs were checked against the oracle's weights; embedded NUL comparison
is tested directly because the weight diagnostic truncates at NUL.

## SIMD route (2026-10-01)

Vector kernels live in `pintail-simd`. They are safe Rust, dispatched at
runtime to AVX2, with hand-written AVX2 bodies only where the
auto-vectorizer falls short. The release binary stays generic x86-64.
This keeps the 2026-07-31 ruling (`unsafe_code = "forbid"`, safe SIMD
crates only) and one portable binary. All numbers below come from one
Ryzen 9 9950X box with 8 vCPU.

Three safe routes were tried:

- **Auto-vectorization alone.** Kernel *shape* is most of the gain. Lane
  arrays as accumulators, `chunks_exact`, and compare results packed a
  byte at a time beat a per-row loop by 2.5-14x, even at the SSE2
  baseline. Building the whole crate with `-C target-cpu=x86-64-v3` adds
  little on top. The hand-written AVX2 compare kernels still run 2.5x
  faster than the v3-compiled portable ones (0.039 vs 0.097 ns/row in
  cache). Some operations the baseline cannot do at all: generic x86-64
  has no `popcnt` and no 64-bit vector compare, so a plain
  `iter().min()` over `i64` stays scalar there (0.68 ns/row) but runs at
  0.058 ns/row with AVX2.
- **`std::arch` from Pintail's own crates.** Intrinsics are safe to call
  inside a `#[target_feature]` function, but calling that function from
  ordinary code is `unsafe` (E0133). This holds even when the whole build
  uses `-C target-cpu=x86-64-v3`; on Rust 1.97 only the caller's own
  attribute counts. Loads and stores take raw pointers. So every route
  into `std::arch` needs an `unsafe` block somewhere, and Pintail's crates
  cannot hold one.
- **Safe wrapper crates.** `pulp` (MIT) checks the CPU at runtime and makes
  the one `#[target_feature]` call itself. Kernels inlined into it compile
  for AVX2 or AVX-512 inside one portable binary. It also exposes every
  x86 intrinsic as a safe method on a token that only exists once the CPU
  has been checked, and it moves values into and out of registers by
  value (`pulp::cast`), never through a pointer. Its dependency tree is
  small and permissively licensed: bytemuck, num-complex, raw-cpuid,
  reborrow, and libm, all MIT, Apache-2.0 or Zlib. `wide` (Zlib,
  Apache-2.0 or MIT) gives fixed-width types, but it picks its instruction
  set at compile time with `cfg(target_feature)`. In a generic build it
  emulates AVX2 with SSE2, and inlining it into a dispatched function does
  not change that. `wide` 1.x also needs Rust 1.89, above the workspace's
  1.88 minimum. `wide` only helps a `target-cpu` build, so it was not
  adopted.

Rules this sets for kernel authors:

- Hand a kernel to the dispatcher as a struct whose `#[inline(always)]`
  method calls an `#[inline(always)]` kernel directly. A closure, or a
  function item, left an out-of-line call compiled for the baseline. The
  dispatcher's AVX2 function was then a two-instruction jump to scalar
  code, and only the disassembly showed it.
- AVX-512 is opt-in (`PINTAIL_SIMD=avx512`). On this machine its
  auto-vectorized copies streamed a 16M-row column 3-5x slower than the
  AVX2 copies, though they matched AVX2 in cache. No kernel has a
  hand-written AVX-512 body: the ones tried (below) won in isolation and
  not in the server, and were removed.
- Where the auto-vectorizer lowers a loop badly, write the AVX2 body by
  hand:
  - Compare-to-bitmask, range tests and flag packing use one compare plus
    one `movemask` per 4, 8 or 32 rows. The auto-vectorizer turns
    compare-and-pack into a chain of shifts and ORs. The hand-written form
    is 4-5x faster in cache and 7-48x faster than a per-row loop.
  - Mask expansion looks up each mask byte in a 256-entry table and does
    one vector add per byte.
  - The exact `i64` sum builds its high halves from 32-bit shifts, because
    AVX2 has no 64-bit arithmetic shift.

  Where the auto-vectorizer does well, keep the plain loop. For `i64`
  min and max the plain fold beats the lane form under AVX2, so each
  instruction set gets the body that wins on it.
- A kernel's loop holds no closure and no call. A closure is a function
  of its own and is compiled for the kernel's instruction set only when it
  is inlined; one with three call sites was not, and every intrinsic in it
  became a call (4 ns a value where the scalar loop took 0.4). A call that
  can be reached inside the loop - even one taken only for the last few
  values - makes the compiler keep the kernel's constants in memory and
  spill each result; splitting the loop into a call-free body and a tail
  halved the unpack kernel's time. Shared loop structure is a macro.
- Building a 256-bit vector out of two 16-byte arrays in memory makes the
  wide load wait on the two narrow stores. Load each half into a 128-bit
  register and join them there.
- The safe intrinsic wrappers stop at AVX-512 F, BW, CD, DQ and IFMA. The
  dispatcher can detect VBMI, VBMI2, VPOPCNTDQ and GFNI but exposes no
  intrinsic of theirs.
- Grouped updates (sum, count, min and max by a precomputed group index)
  are scatters, and they do not vectorize.
  Interleaving partial tables to
  break the store-to-load chain on repeated groups measured within noise.
  The kernel's value is one typed pass per batch, without per-row
  dispatch, `Option` or `Result`. A fused sum and count measured 1.4x
  faster than the equivalent per-row loop.
- Gather stays plain checked indexing. Clamping indices doubled its cost,
  and hardware gathers were no faster.
- Float sums from `sum_f64` are reassociated across eight lanes. They are
  exact for integer-valued data. Any path that promises a summation order
  must not use them. `sum_by_group_f64` keeps row order.
- `PINTAIL_SIMD=off` runs the baseline copy in the same binary, for A/B
  measurement and for ruling the dispatch out when an answer is wrong.
  `cargo bench -p pintail-simd` reports each kernel against a per-row loop
  and against its undispatched copy.

**Build target: stay generic x86-64.** Two alternating rounds of the
20M-row engine track compared the current engine built generic and built
with `-C target-cpu=x86-64-v3`. The figures are the per-query minimum
over 15 runs, in ms, for round 1 / round 2:

| Query | generic | x86-64-v3 |
|---|---|---|
| Q2 | 27 / 26 | 23 / 24 |
| Q3 | 55 / 54 | 59 / 56 |
| Q4 | 84 / 82 | 80 / 86 |
| Q5 | 52 / 51 | 45 / 50 |
| Q6 | 151 / 147 | 162 / 163 |
| Q7 | 108 / 110 | 105 / 111 |
| Q8 | 168 / 165 | 162 / 171 |

Q2 and Q5 gain 5-12%, Q6 loses 8-10%, and the rest is noise. The engine's
hot loops are still per-row, and the compiler cannot vectorize them at any
target. A v3 baseline would also stop the binary from starting on CPUs or
VMs without AVX2, such as a hypervisor's generic CPU model. Runtime
dispatch already gives the kernels their AVX2 copies. Re-measure once the
batch-at-a-time scan and aggregation loops call these kernels. Moving the
baseline to x86-64-v2, which adds `popcnt` and is near-universal, is the
cheaper next step to measure then.

**Build target, re-measured after the batched loops (2026-10-01): still
generic.** The scan, filter and aggregation loops now run a batch at a
time, so the same engine commit was built three ways - generic,
`-C target-cpu=x86-64-v2` and `-C target-cpu=x86-64-v3` - and run on the
20M-row engine track (result memo off) against one replica, each build in
a container under the benchmark's limits (8 CPUs, 8 GB). Three rounds
rotated which build went first; every query ran twice to warm and fifteen
times measured per round, through the HTTP query endpoint. Every answer
was identical across builds and rounds. The figures are the median and
the minimum in ms over the 45 runs, and the server's CPU time per run in
ms:

| Query | generic | x86-64-v2 | x86-64-v3 |
|---|---|---|---|
| Q2 | 6.9 / 5.4 / 31 | 6.7 / 5.5 / 31 | 6.5 / 5.1 / 30 |
| Q3 | 20.4 / 18.8 / 119 | 20.2 / 18.8 / 119 | 20.1 / 18.8 / 117 |
| Q4 | 29.9 / 27.0 / 176 | 28.4 / 26.8 / 173 | 28.0 / 26.3 / 169 |
| Q5 | 14.8 / 13.0 / 79 | 14.6 / 13.5 / 82 | 13.6 / 12.9 / 76 |
| Q6 | 52.8 / 46.1 / 295 | 47.6 / 43.6 / 285 | 47.2 / 44.1 / 281 |
| Q7 | 35.3 / 31.0 / 213 | 34.3 / 30.8 / 220 | 33.4 / 30.2 / 213 |
| Q8 | 31.1 / 29.3 / 159 | 32.7 / 28.2 / 163 | 31.3 / 29.1 / 161 |

Q6 is the one query that moves beyond the run-to-run spread: both wider
targets take about 10% off its median and 4-5% off its minimum and CPU
time. Q4 and Q5 gain 5-8% at the median under v3 and 1-3% at the minimum;
Q2, Q3, Q7 and Q8 sit inside the spread at either target, and the Q6 loss
the earlier v3 measurement showed is gone. v2 gives most of what v3 gives
on Q6 and nothing measurable elsewhere. Neither is a reason to give up a
binary that starts on any x86-64 machine: the kernels already dispatch to
AVX2 at run time, and what is left for a wider baseline is a few percent
on one query. The next thing worth measuring is the Q6 path itself
(grouping by a high-cardinality key, then a top-k), to find which loop
gains from `popcnt` or wider vectors and give that loop a dispatched
kernel instead.

The three binaries came from the pinned toolchain on the measuring box and
ran in a plain base image, not the release image; the comparison is
between targets, not against published release figures.

**What the kernels are worth, and two more of them (2026-10-02).** The
crate's own contribution had not been measured, so it was switched off in
one binary (`PINTAIL_SIMD=off`) and compared with itself: the 26-case
instruction suite, and the 20M-row engine track with the binaries
interleaved (one run each per cycle, order rotating, six rounds of fifteen
cycles, result memo off). The kernels were then the compare and range
kernels of a filter and nothing else: off, a filtered count cost 7% more
instructions, a filtered monthly aggregate 9%, a time-window aggregate
2-3%, and every unfiltered `GROUP BY` the same to the instruction. On the
server that was 5% of Q2's time and CPU, 2-3% of Q5's, and nothing
measurable on Q3, Q4, Q6, Q7 or Q8.

The time in those queries is in decoding bit-packed columns, translating
dictionary codes and folding, none of which the compiler vectorizes: the
per-width unpack loop compiles to scalar loads, shifts and masks with not
one vector instruction. Two AVX2 kernels were kept.

- **Unpack.** Eight values of `w` bits fill `w` bytes, so a run of eight
  starts on a byte and the position of each value inside it depends on the
  width alone: a constant byte shuffle moves each value into its 64-bit
  lane, a per-lane shift aligns it, a mask trims it, and the block's base
  is added while the value is in the register. Four values a step, two to
  a 128-bit lane, widths to 57. Decoding and appending a 16,384-value
  block takes 0.13 ns a value at every width, where the per-width scalar
  loop takes 0.33 (11 bits), 0.40 (21 bits) and 0.65 (47 bits).
- **Code translation.** A dictionary of at most 8 values fits a register,
  and a register permutation is then the lookup; one running maximum
  replaces the bounds check a row.

What they buy is fewer instructions more than less time: the grouped
aggregates of the suite fall 4-20% in instructions, and the same queries
on the 20M-row server by the few percent recorded with the change. These
loops are bounded by what moving eight bytes a value costs, and a query's
decode is a fraction of its whole.

**Tried and removed.** AVX-512 bodies for both kernels (a 16-bit
permutation for the unpack, a 32-entry permutation for the codes) and a
few-group fold that kept each group's count, sum, minimum and maximum in
registers, one comparison and one masked add a group for eight rows. Each
beat its AVX2 or scalar form in isolation (the unpack 0.11 ns a value
against 0.13). In the server, on the one AVX-512 machine measured (a Zen 5
desktop part, 8 virtual CPUs), turning them on gave back what the AVX2
bodies had won on Q3, Q4 and Q8. Wiring the fold into the packed
aggregate also cost the highest-cardinality `GROUP BY` 3-5% of its cycles
at every dispatch level, kernels off included. The cost followed that one
file - with it alone put back the query was level with the engine before -
and it came with one instruction a row fewer and 4% more first-level cache
misses: a fold that scatters into 100,000 slots is decided by its memory
traffic, and hardware counters, not instruction counts, are the instrument
for it.

**Build target, with the kernels in (2026-10-02): still generic.** The
same commit built generic, `-C target-cpu=x86-64-v3` and `x86-64-v4`,
interleaved as above; CPU time per run in ms, and the change against the
generic build:

| Query | generic | x86-64-v3 | x86-64-v4 |
|---|---|---|---|
| Q2 | 38.3 | 34.0 (-11%) | 34.3 (-10%) |
| Q3 | 124.6 | 118.0 (-5%) | 116.2 (-7%) |
| Q4 | 193.3 | 186.3 (-4%) | 185.7 (-4%) |
| Q5 | 82.6 | 75.3 (-9%) | 81.1 (-2%) |
| Q6 | 397.3 | 379.7 (-4%) | 368.2 (-7%) |
| Q7 | 237.6 | 227.1 (-4%) | 236.0 (-1%) |
| Q8 | 177.7 | 176.1 (-1%) | 172.7 (-3%) |

(Measured before the removals above, on the previous segment format; all
three builds ran the same kernels.) A v3 build is worth 4-11% of CPU time
on five of the seven, and a v4 build no more than that except on Q6. Which
loops gain was not broken down. It is not free: a v3 binary
does not start on a CPU or a hypervisor CPU model without AVX2. Shipping it
means a second artifact per release (the image built twice and tagged by
level, or one image holding both binaries behind a launcher that reads the
CPU's features before it execs one), each gated on its own, and the
generic one staying the default. Until a deployment asks for it the release
stays one generic binary.

**The release profile, profile-guided builds and a second binary
(2026-10-02).** Each build setting was measured alone on the current
engine, and a profile-guided build was given a training run that needs no
source database; the tables, the method and the release proposal are in
`docs/release-builds.md`. What was decided:

- **The profile in `Cargo.toml` stays.** Fat LTO, no LTO, sixteen codegen
  units and size-optimized control-plane crates each lose or stay inside
  the spread between two processes of one binary. `panic = "abort"` is
  ruled out by design, not by measurement: the wire server contains a
  panicking statement with `catch_unwind`.
- **The same-commit spread is not the build.** Builds of one commit from
  different checkouts and target directories carry identical code; the
  few percent between them is between processes. Comparisons now start
  fresh processes every round and read the figure across rounds;
  `scripts/ab-build.sh` makes two builds of a revision the same file, so
  a checksum settles whether two binaries are one build.
- **Profile-guided builds stay opt-in, with a training run that runs
  anywhere** (`scripts/pgo-build.sh`, `benchmark/pgo-train.ts`): about 5%
  across Q2-Q8, 15% on the widest aggregate and 7-14% on small statements,
  four fifths or more of what training on the 20M-row replica gives, for
  eight minutes of build. Compiled for x86-64-v3 as well, about 11%.
- **The post-link layout pass is available and not proposed.** It
  installs from the distribution's packages and its binary answers
  identically, but over the profile-guided build it adds half a percent
  across the seven queries (inside the spread), 4 points on the filtered
  count and 6 on a key lookup, for nine and a half more minutes: its
  instrumented binary runs the training three times slower. Its output
  also drops the line tables, so a backtrace from it has no file and
  line.
- **A second binary beside the generic one is the way to ship the gain**,
  chosen at start by the processor's flags. Built behind
  `PINTAIL_X86_64_V3=1` in the `Dockerfile`, default off; the release
  workflow is unchanged until the owner applies the proposal.

**The release ships one portable profile-guided binary (owner decision,
2026-10-04).** Re-measured on the current engine, the portable
profile-guided build is -7.8% across Q1-Q8 and -10% to -16% on a key
lookup with identical answers; the x86-64-v3 profile-guided build adds
2.4 points across Q1-Q8 on top. That margin does not pay for a second
binary, a launcher that trusts the processor flags the kernel reports, and
a binary that dies with SIGILL when the choice is forced or wrong. So the
two-binary proposal above is withdrawn: the `Dockerfile` builds one binary,
profile-guided for the platform's generic target, by default
(`PINTAIL_PGO=1`; `0` builds plain), `PINTAIL_X86_64_V3` and
`scripts/pintail-launch.sh` are gone, and the release workflow checks on
each architecture's own runner that the image reports
`build_target=generic build_variant=pgo`. The training runs inside the
image build, not on a CI host before it: the binary is then trained and
linked under the runtime base's toolchain and glibc (a binary built on a
newer host needs a newer glibc than the bookworm base has), and the
training needs no source server, so the build stays one self-contained
step. Vector kernels keep their runtime dispatch (`PINTAIL_SIMD`), which
is how the generic binary uses AVX2 and AVX-512 where they exist.

### What planning takes is measured, not foreseen

A table expression is planned again for every reader, though its bound query is
shared, and binding copies an operand for every comparison made of it and a
query for every form it is rewritten to. The copies multiply where such things
are inside each other, so a statement of a few hundred bytes could take
gigabytes and end the server.
Rules about a statement's shape were tried and dropped: each review found a
shape they did not foresee, and they refused ordinary ones.

The allocator counts for each thread what it hands out and takes back. The
counts are read wherever a part of a statement is copied and at each step of
binding, planning and parsing, which costs about a nanosecond. A statement is
stopped when what it holds passes its own memory limit
(`PINTAIL_QUERY_MEMORY_LIMIT_BYTES`), when the server's shared budget has no
room for it, when it has been given 256 times its limit in all, when its time
is up, and when it is killed. Memory that another thread made and this one
frees is not taken for room: what is held is counted from the least the thread
has held since.

- **A plan is charged for as long as it is there.** What planning holds beyond
  the first 8 to 16 MB is taken from the shared budget in the statement's name,
  and what the plan and its operators hold, about twice the plan, stays charged
  until the statement ends. All plans together may have three quarters of the
  budget, so that statements which plan cannot fill it. Where there is no room,
  cached blocks are given back and planning waits like an operator does.
- A kept plan is counted with what it was measured to hold, and one of more
  than 2 MB is not kept.
- **Who counts what, and from when to when.**
  - *Reading, binding, planning:* the thread's counters, from the first token
    to the finished plan, in one scope for reading the text and one for
    binding and planning, each up to the statement's memory limit. Copies of
    a query or a plan that are made while the statement runs are in scopes of
    their own.
  - *The syntax, the plan and the operators made of it:* the shared budget, in
    the statement's name, from when they are made until the statement ends:
    what the syntax and the plan were measured to hold, and the plan once more
    for the expressions and columns its operators copy out of it. The
    operators and open scans are counted one by one as they are built, up to
    the statement's memory limit. All of it is beyond the first 8 to 16 MB of
    each. A round of a recursion gives back what it built.
  - *Rows, tables of joins and groups, sorts:* the operators themselves, from
    when they take the memory until they give it back, up to the memory limit
    and in the shared budget. This is what it was before.
  - *Plans kept for later:* the plan cache, up to its own size.
- **What no one counts:** the first 8 to 16 MB of each scope; what an operator
  allocates beside its own size, its expressions and its columns; what a
  round of a join reads ahead for the threads of the pool, up to a quarter of
  what the statement has left, while its input works; one copy of a subquery
  that is answered row by row; the text itself; memory the allocator
  has back and the system not yet; and stacks. The process can therefore hold
  more than the shared budget says. The watchdog looks at the process as a
  whole and ends the largest statement when it nears its limit.
- **There is no margin at the top.** The syntax, the plan, the operators and
  the rows of one statement may each come up to its limit, so that a
  statement can make the process hold several times that. With 16 and with 32
  clients that all send statements just under the limit, a server in a
  container of 4,096 MB held between 3.6 GB and all of it, in four of six
  runs up to the last megabyte. It lived through every run and answered each
  ordinary statement beside them, where the version before ended each time.
  The budget's size was left as it is.
- **Not one scope for the whole statement.** Rows are made on the thread that
  runs the statement and freed by the one that sends them, so to that count a
  long answer would hold all it ever sent.
- Text is read on a connection's own task only where it is short and takes a
  few milliseconds. Whatever takes more, in any of the ways a statement comes
  in, is read by a worker within the statement's time and memory.
- That no copy goes unseen cannot be told from the source, as a copy of a
  large part looks like one of a small one. A test gives a large operand to
  every function and to each clause that is written out more than once, and
  measures the most that is taken between two looks. It reads the names of
  the functions out of the binder's source, so a new one is in it without
  being listed; a new clause has to be added.
- **`tikv-jemalloc-ctl` may be a normal dependency (owner decision,
  2026-12-25).** It reads the counts through a safe interface; the
  allocator itself was one already. With another allocator, as in a test
  binary that does not set it, nothing is counted and nothing is stopped.
- **A stop unwinds.** A copy cannot return an error, so the check unwinds to
  the scope round the work, by the way that does not call the panic hook:
  nothing is logged or reported. Any other panic goes on as before. What
  binding changes outside itself is undone by guards, and a test stops a set
  of statements at every check there is and runs others after each.
- Memory answers 1105, as the limit does in a running statement, and time
  3024, as in `MySQL`; before, time answered 1317, which is now only what a
  statement answers that was killed or stopped to free memory. None of them
  is a syntax error.
- The parser reads some words twice, as an expression and as a name, and a
  statement of such words inside each other doubles its work with each. It
  is refused after two million operands and 256 for each token, which takes
  one to two seconds. The time limit stops it sooner, but there may be none,
  and a connection reads some statements before they run.
