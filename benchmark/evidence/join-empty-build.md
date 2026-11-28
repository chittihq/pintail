# An empty build side leaves the probe side unread

An inner or semi hash join pairs every probe row with a build row, so a
build side that finishes empty means the join answers nothing, whatever
the probe side holds. The join still pulled its whole probe side: in a
plan where a filtered dimension matched no row, the fact table beneath the
join was decoded, keyed and probed row by row to find no partner for any
of them.

The join now replaces its probe input with an empty one as soon as an
inner or semi build finishes with no key (a spilled build is left alone).
Left and anti joins keep every probe row and are unchanged. The reverse
case, an empty probe side skipping the build, already existed (the probe
peek). `ExecCounters::probes_skipped_empty_build` counts the joins that
took the new path.

## Where the time went (before)

`PINTAIL_PROFILE=1`, TPC-H SF1 Q9 shape (the seeded part types are not the
specification's, so `p_type LIKE '%POLISHED STEEL'` selects nothing):
the join of `lineitem` and `supplier` with `part` built an empty table,
then probed it with all 6,000,749 line items (about 400 ms between the
scan, the inner join and the probe); the join above it, on two keys, built
`partsupp` (about 480 ms) before its probe answered nothing.

After: the line item scan stops after its first 131,072 rows (the 8,192
the child join peeks at before building), and the statement is the
`partsupp` build alone.

## Before / after

An 8-vCPU box (AMD EPYC, `/dev/kvm` present), release builds of base
`e0cc8d6e` (with the packed three-valued filters) and this commit, one
server per arm each on its own copy of one SF1 replica, settled memo off,
`PINTAIL_COMPACTION_INPUT_ROWS=1` on both arms, both idle before the first
query. Six cycles, each query once per arm per cycle, arm order rotating.
Every answer identical across arms and equal to MySQL 8.4's.

| Query | base median (min-max) ms | head median (min-max) ms | CPU ms base / head |
|---|---:|---:|---:|
| q09-product-type-profit (Q9 shape, empty on this data) | 811 (773-858) | 444 (419-471) | 1,240 / 490 |
| q07-volume-shipping (TPC-H Q7) | 314 (299-324) | 314 (305-317) | 790 / 800 |
| q08-market-share (Q8, `p_type LIKE '%STEEL'`) | 266 (253-273) | 255 (244-278) | 1,000 / 970 |
| q05-local-supplier-volume | 161 (153-174) | 163 (154-176) | 290 / 290 |
| q01-pricing-summary | 82 (75-90) | 86 (83-95) | 490 / 510 |

Q9 is 1.8x faster and uses 2.5x less CPU; the rest sit inside their
spread (no build side of theirs is empty). The same pair measured on the
older base `4b7380bf` gave Q9 818 (781-835) to 465 (425-495) ms.

## Not done: the build above an empty join

What is left of Q9 is the two-key join building `partsupp` before it
learns its probe side is empty. Initializing the probe side's joins first
would tell it, but the two-key join restricts the line item scan beneath
those joins by its build's keys, and that restriction is only handed to a
scan whose joins have not started: settling them first cost Q5 its
restricted scan (857,148 of 6,000,749 rows read) and failed
`join_order::cyclic_join_avoids_dimension_fanout_and_preserves_nullable_matches`.
It was dropped.

## Correctness

`crates/pintail-exec/tests/integration/empty_build_probe.rs`: a comma
join whose dimension filter keeps nothing answers no row with the counter
at one; a dimension filter that keeps one row probes as before (thirty
rows, counter zero); a LEFT JOIN onto an empty derived table keeps all
60,000 probe rows with the counter at zero.
