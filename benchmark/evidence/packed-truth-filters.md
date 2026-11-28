# Filter predicates as packed three-valued masks

TPC-H Q7 keeps the rows whose supplier and customer nations are a named
pair in either direction: `(n1.n_name = 'A' AND n2.n_name = 'B') OR
(n1.n_name = 'B' AND n2.n_name = 'A')`. That predicate sits in a Filter
above the joins and reads text gathered from the two nation sides, and
it took most of the statement.

## Where the time went (before)

`PINTAIL_PROFILE=1`, TPC-H SF1, base `4b7380bf`: the Filter over 1,713,846
joined rows in 457 batches spent 598-643 ms of its own (984 ms with its
input) and kept 5,470 rows; the statement took 884-1,028 ms.

The packed filter kernels answer text equality with a constant by folding
each distinct text of the batch once, but gave up past 16 distinct texts.
The gathered nation name has 25, so every batch declined, and the
predicate went to the general column kernels: every row's text compared
under the collation four times, each answer built as a per-row truth
value, and the `AND`s and `OR` combined value by value.

## The change

`filter_batch` asks the predicate for packed three-valued answers first.
Every `AND`, `OR` and `NOT` node over comparisons answers with two masks,
one bit per row: the rows whose answer is TRUE and the rows whose answer
is known. The second side of a connective is asked only about the rows the
first side left open (not FALSE for `AND`, not TRUE for `OR`). A text
column against a constant compares each distinct text once under the
column's collation, keyed by its 16-byte view (or its bytes, for a text
longer than a view holds), and every other row reuses that answer; no row
builds a value. Other leaves are the packed filter kernels' answers as
before, which say only which rows are TRUE, so a `NOT` above one declines.
A predicate with a leaf no packed kernel answers declines whole and runs
the way it did before, so the warnings and errors raised are unchanged.

With the change the Filter's own time is 24-25 ms; its input (the joins)
is unchanged.

## Before / after

An 8-vCPU box (AMD EPYC, `/dev/kvm` present), release builds of base
`4b7380bf` and head, one server per arm each on its own copy of one SF1
replica, settled memo off, `PINTAIL_COMPACTION_INPUT_ROWS=1` on both arms,
both idle before the first query. Eight cycles, each query once per arm per
cycle, arm order rotating. Every answer identical across arms, and every
query below plus q03 and q10 equal MySQL 8.4's text byte for byte.

| Query | base median (min-max) ms | head median (min-max) ms | CPU ms base / head |
|---|---:|---:|---:|
| q07-volume-shipping (TPC-H Q7) | 853 (804-885) | 278 (257-339) | 1,310 / 720 |
| q01-pricing-summary | 72 (69-80) | 73 (70-86) | 450 / 450 |
| q05-local-supplier-volume | 140 (120-171) | 131 (121-171) | 250 / 250 |
| q08-market-share | 244 (219-303) | 251 (213-337) | 940 / 930 |
| q09-product-type-profit | 749 (724-874) | 751 (714-796) | 1,110 / 1,110 |
| x3 `GROUP BY` text, `SUM(int * int)` | 58 (53-75) | 62 (47-67) | 90 / 90 |
| x4 `GROUP BY YEAR(l_shipdate)` | 81 (76-142) | 81 (77-143) | 460 / 470 |
| x5 `GROUP BY 1` over a year | 19 (16-32) | 19 (17-33) | 90 / 90 |
| x6 x4 with a filter | 38 (35-73) | 37 (36-78) | 200 / 210 |
| x7 `GROUP BY YEAR, MONTH` | 146 (142-177) | 144 (142-332) | 860 / 850 |

Q7 is 3.1x faster; every other query sits inside its spread.

## Correctness

`crates/pintail-exec/tests/integration/packed_truth_filters.rs` joins a
shipment table to a port table twice, with 48 port names that include
case and trailing-space variants a `utf8mb4_general_ci` column folds
together, a name longer than a view holds, and a NULL. It checks an `OR`
of text pairs, a long text, `NOT` over the route, NULL beside TRUE and
FALSE under `AND`, `OR` and `NOT`, and ordering comparisons of text,
each against the predicate decided in the test with three-valued logic,
and asserts from the counters that the packed path answered and that a
connective skipped its second side for rows its first side decided.
