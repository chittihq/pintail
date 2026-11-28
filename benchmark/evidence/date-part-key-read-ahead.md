# Computed arguments under a date-part key, read ahead on the workers

`SELECT YEAR(d), SUM(price * (1 - rate)) ... GROUP BY YEAR(d)` with a
decimal product wider than a two-pass lane carries (DECIMAL(31,4) here)
takes the small-group column fold: one expression key, few groups. The
fold already evaluated the key and folded each window's row ranges on the
pool, but it pulled the window's batches one at a time, so the scan's
decoding, its filters and the projection of the computed arguments ran on
the query's thread while the pool waited for the window.

The fold now fills its windows from fused rounds (the read-ahead the
grouped general path and the ungrouped fold already use): the workers
decode, filter and project each batch, and the batches queue in input
order with their reservations held. Only a parallel fold reads ahead; a
projection that is not row-pure (RAND(), a clock read, a variable)
declines the rounds and the fold pulls as before. A batch whose projection
would raise a warning is handed back and projected on the query's thread
in input order, and a round reads no more batches than the window has room
for, so warnings are raised in the pulled path's order.

## Where the time went (before)

`PINTAIL_PROFILE=1`, TPC-H SF1 (6,000,749 line items), base `713debf5`:
x4 HashAggregate self 300 ms of 316 ms, Scan 15 ms pulled; the profile
note reads "small-group column fold: 8 groups ... 4 parallel windows over
91 row ranges, 0 serial windows". With the change the scan line reads
"folded in place" and the statement is 132 ms.

The earlier evidence in `fused-computed-projection.md` put x4 at 1,180 ms on
an older base; the phase 1 work since then (decimal unit chains, shared
subtrees) had already brought it to about 330 ms before this change.

## Before / after

An 8-vCPU box (AMD EPYC, `/dev/kvm` present), release builds of base
`713debf5` and head, one server per arm each on its own copy of one SF1
replica, settled memo off, `PINTAIL_COMPACTION_INPUT_ROWS=1` on both arms,
both idle before the first query. Six cycles, each query once per arm per
cycle, arm order rotating. Every answer identical across arms, and x4-x7,
q07 and q08 equal MySQL 8.4's text byte for byte.

| Query | base median (min-max) ms | head median (min-max) ms | CPU ms base / head |
|---|---:|---:|---:|
| x4 `GROUP BY YEAR(l_shipdate)`, `SUM(p * (1 - d))` | 345 (275-379) | 171 (127-184) | 850 / 930 |
| x5 `GROUP BY 1` over `YEAR(o_orderdate)`, `SUM(o_totalprice * 2)` | 56 (43-74) | 34 (29-44) | 180 / 180 |
| x6 x4 with a filter and `SUM(p * (1 - d) * (1 + t))`, `COUNT(*)` | 131 (121-151) | 64 (52-75) | 340 / 360 |
| x7 `GROUP BY YEAR, MONTH` (general path) | 266 (217-298) | 249 (222-314) | 1,520 / 1,490 |
| q01-pricing-summary | 158 (132-174) | 157 (134-166) | 1,000 / 950 |
| q05-local-supplier-volume | 335 (266-426) | 377 (212-474) | 580 / 600 |
| q07-volume-shipping (TPC-H Q7) | 1,569 (1,219-1,768) | 1,492 (1,163-1,731) | 2,650 / 2,580 |
| q08-market-share (Q8, part filter `p_type LIKE '%STEEL'`) | 514 (399-569) | 510 (413-591) | 2,130 / 2,150 |
| q09-product-type-profit (Q9 shape, empty on this data) | 1,251 (1,207-1,414) | 1,334 (1,203-1,417) | 2,050 / 2,130 |
| x3 `GROUP BY` text, `SUM(int * int)` | 86 (61-97) | 73 (52-96) | 190 / 170 |

x4 is 2.0x faster, x5 1.6x and x6 2.0x; the rest sit inside their
spread. The seeded part names and types are not the specification's, so
Q8's and Q9's part filters were adapted; Q9 still selects nothing here.

## Q7, Q8 and Q9 are not key-bound

Their grouped key is computed over join output, which has no fused round,
and their time is elsewhere: in Q7 a Filter over 1.7M joined rows (the
nation pair's OR) takes 984 ms of 1,605 ms and the aggregate 13 ms; in Q8
and Q9 the hash joins take the whole statement. The key and projection
over the 5,470 joined rows that reach Q7's aggregate cost about 110 ms on
the query's thread. Moving them is a join-output fused round, not a
change to how the key is classified.

## Correctness

`crates/pintail-exec/tests/integration/fused_computed_projection.rs`
gains two `GROUP BY YEAR(shipped)` cases, one whose argument divides by
zero in one segment. Each runs as written and with a `RAND()` aggregate
beside it that keeps the projection on the query's thread, and asserts the
same rows and warning count, every batch but the first (and the warning
one) projected on a worker, and the profile naming the small-group fold
with its read-ahead rounds.
