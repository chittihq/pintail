# Probe-side key membership for inner joins (TPC-H SF1 Q7, Q8, Q9)

An inner or semi join on one integer key now hands its probe scan the
build's exact keys once the build is complete. The scan tests the key
column first and decodes the rest of a row only when some build row holds
its key, so probe rows the join would reject never leave storage and never
reach the joins between the scan and this one. The test reaches the probe
input itself (through filters) or a scan beneath unstarted inner joins on
the probe side, which also gets the key span. A join whose build is small
by estimate (up to 2^20 rows) and whose keys can reach such a nested scan
no longer peeks at its probe first, since the peek starts those joins and
their scans can then no longer be narrowed.

The test is exact: a bitmap over the key span, or a hashed set of at most
65,536 keys when the span is wider than 2^24. It is skipped when the keys
fill seven eighths of their span (the scan already narrows to the span),
when the build spilled, and for every join where dropping unmatched probe
rows would be wrong: left and anti joins, null-safe keys, composite keys,
and any key that is not compared as an integer (decimal, text, mixed
numeric). Several joins can hand one scan a test, on one column or
several; a row must pass them all.

## Method

- An 8-vCPU box (`/proc/cpuinfo` model name `AMD EPYC`, `/dev/kvm`
  present). Release builds of the base and of this commit, each in its
  own target directory.
- One server per arm on its own copy of the same SF1 replica (6,000,749
  line items), `PINTAIL_DISABLE_SETTLED_MEMO=1`,
  `PINTAIL_COMPACTION_INPUT_ROWS=1`, 4 GiB query ceiling; both arms idle
  before the first query.
- One warm-up pass, then nine cycles; each cycle runs every query once on
  each arm, arm order rotating. Wall from the client over
  `POST /api/query`, process CPU from `/proc/<pid>/stat`.
- Q7 and Q8 as specified. This generator has five part types, each a
  fifth of the parts, and part names carry no colours, so the spec's Q9
  filter has no equivalent: `q09` filters on `p_type LIKE '%POLISHED
  STEEL'` (matches no part, so its build is empty) and `q09g` on `p_type
  LIKE '%STEEL' AND p_size <= 13` (10,439 parts, 5.2%, the selectivity of
  the spec's colour filter).
- Same-binary floor, measured in an earlier run of the same harness with a
  second base server as a third arm: medians within 3% of base on every
  query.

## Results

Measured on top of `e656e0da` (dev with the packed three-valued filters,
the empty-build probe skip and the OR-implied relation filters), base =
that commit. Nine runs per arm, wall milliseconds.

| Query | base median (min-max) | after median (min-max) | CPU ms base / after | after vs base |
|---|---:|---:|---:|---:|
| q07 | 35 (31-40) | 28 (26-33) | 150 / 120 | 1.25x |
| q08 | 198 (184-227) | 54 (49-62) | 840 / 170 | 3.7x |
| q09 (empty part build) | 317 (306-371) | 308 (298-341) | 380 / 310 | within noise |
| q09g | 454 (441-483) | 341 (329-399) | 1,070 / 500 | 1.33x |

Q8: the order and part builds' keys reach the line item scan beneath two
inner joins, and 67,642 of its 6,000,749 rows (1.1%) go on to the joins
that used to see all of them. In the profile the supplier join's own time
fell from about 110 ms to 2.4 ms, and the query's peak reservation from
194 MiB to 21 MiB.

Q7: the OR-implied filters already in the base leave two nations on each
side; their supplier and order builds' keys now reach the line item scan,
which hands 135,189 rows to the joins instead of the 1.7 million its date
range keeps.

Q9g: the part keys leave 313,877 of 6,000,749 line items. What remains is
building the composite-key join on partsupp (800,000 rows, about 330 ms
in the profile), which no probe-side test reaches: its keys would have to
come from the part build, in another subtree, through the equality
`ps_partkey = l_partkey = p_partkey`.

Q9 as written has an empty part build, which the base already answers by
leaving the probe side unread.

Measured earlier against `4b7380bf` (before those three changes), same
box and harness: Q8 199 -> 55 ms, q09g 467 -> 355 ms, Q7 704 -> 709 ms
(its builds then held every key, so there was nothing to drop).

## Correctness

Every answer from both arms, in the warm-up and in all nine cycles, was
compared with MySQL 8.4's text-protocol answer for every cell, row order
included: no mismatch. `tests/integration/probe_membership.rs` checks
inner, semi (`IN` and `EXISTS`), left, anti and null-safe joins, signed
against unsigned keys, decimal keys against integer keys (`12.0` matches,
`12.5` does not) and `utf8mb4_general_ci` text keys differing in case and
trailing spaces, against arithmetic over the generators, and that only the
integer inner joins handed their scan a test.
