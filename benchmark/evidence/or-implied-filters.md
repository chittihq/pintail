# Each relation takes the filter a cross-relation OR implies of it

TPC-H Q7 filters on
`(n1.n_name = 'FRANCE' AND n2.n_name = 'GERMANY') OR (n1.n_name = 'GERMANY' AND n2.n_name = 'FRANCE')`.
The OR reads two relations, so it stayed in a Filter above the six-table
join and was tested on every joined row. Yet a row passes only when one
branch holds, which takes that branch's `n1` conditions holding: no row
passes unless `n1.n_name = 'FRANCE' OR n1.n_name = 'GERMANY'`, a condition
on `n1` alone. Likewise for `n2`.

Predicate pushdown now derives, for every OR left above a join (in a WHERE
filter, or in an inner join's ON condition), one implied condition per
relation that every branch constrains: the OR of each branch's conditions
on that relation. The implied condition is pushed below the join by the
existing pushdown rules, which never place a condition on the null-supplying
side of an outer join; an outer or semi join's ON condition gives nothing.
The OR itself stays where it was, because the implied conditions together
are weaker (they admit `FRANCE`/`FRANCE`).

It holds in three-valued logic: a branch is true only when each of its
parts is, so the implied condition is true wherever the OR is, and rows
where the OR is false or NULL are dropped above either way. Since the
implied condition runs on rows the OR would never have been tried on, only
parts that can neither fail nor warn are taken: a column compared with a
non-NULL constant of the column's own type (no ENUM), `IS [NOT] NULL` of a
column, and AND or OR of those. A volatile or subquery-bearing OR gives
nothing, and a branch with no such part on a relation implies nothing for
it. A condition already present on the scan is not added twice.

## Where the time went (before)

`PINTAIL_PROFILE=1`, SF1 Q7, base `4b7380bf`: a Filter over 1,713,846
joined rows took 573 ms self of an 868 ms statement. After: both nation
scans carry the implied condition and read 2 rows; supplier keeps 788 of
10,000 rows and customer 12,133 of 150,000; 10,954 joined rows reach the
Filter, which takes 0.5 ms; the statement is about 45 ms.

## Before / after

An 8-vCPU box (AMD EPYC, `/dev/kvm` present), release builds of the
<<<<<<< Updated upstream
previous commit (the empty-build join) and this one, the same harness and
cycles as `join-empty-build.md`. Every answer identical across arms and
equal to MySQL 8.4's.

| Query | before median (min-max) ms | after median (min-max) ms | CPU ms before / after |
|---|---:|---:|---:|
| q07-volume-shipping (TPC-H Q7) | 861 (834-908) | 45 (42-48) | 1,340 / 170 |
| q08-market-share | 256 (244-273) | 268 (251-284) | 1,010 / 1,050 |
| q09-product-type-profit | 465 (425-495) | 467 (431-478) | 510 / 510 |
| q05-local-supplier-volume | 159 (148-175) | 163 (140-167) | 270 / 280 |
| q01-pricing-summary | 82 (76-90) | 84 (75-88) | 510 / 490 |

Q7 is 19x faster. Q8, Q9, Q5 and Q1 have no OR across relations and plan
identically; their differences sit inside the spread.
=======
previous commit (the empty-build join, on top of the packed three-valued
filters of `3ac1adad`) and this one, the same harness and cycles as
`join-empty-build.md`. Every answer identical across arms and equal to
MySQL 8.4's.

| Query | before median (min-max) ms | after median (min-max) ms | CPU ms before / after |
|---|---:|---:|---:|
| q07-volume-shipping (TPC-H Q7) | 314 (305-317) | 43 (42-49) | 800 / 160 |
| q08-market-share | 255 (244-278) | 279 (241-287) | 970 / 1,060 |
| q09-product-type-profit | 444 (419-471) | 490 (438-505) | 490 / 540 |
| q05-local-supplier-volume | 163 (154-176) | 167 (155-189) | 290 / 290 |
| q01-pricing-summary | 86 (83-95) | 83 (74-90) | 510 / 480 |

Q7 is 7.3x faster on top of the packed filters (before them, the same
change took Q7 from 861 (834-908) to 45 (42-48) ms, 19x). Q8, Q9, Q5 and
Q1 have no OR across relations and plan identically; Q8 and Q9 read high
in this run, and a ten-cycle rerun of the two arms alone put them level:
Q8 253 (233-308) / 248 (235-316) ms, Q9 424 (396-465) / 431 (389-449) ms.
>>>>>>> Stashed changes

## Correctness

Optimizer unit tests: the Q7 shape gives each relation one implied
predicate and keeps the OR, through a comma join and an explicit inner
join's ON; a branch silent on a relation implies nothing for it; a WHERE
OR above a LEFT JOIN gives the preserved side its share and the
null-supplying side nothing (the join stays LEFT because the OR accepts a
null-extended row), and a LEFT JOIN's ON gives nothing; a volatile OR and
a computed comparison give nothing.
