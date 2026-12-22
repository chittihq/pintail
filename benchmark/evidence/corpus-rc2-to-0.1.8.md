# The oracle corpus on 0.1.8-rc2 and on dev before 0.1.8

Measured 2026-12-22 on an 8-vCPU, 16 GB box (AMD EPYC 4584PX, KVM). One
MySQL 8.4 held the corpus fixture at scale 10,000 (80,000 to 260,000 rows a
table); each Pintail build replicated it into its own container, limited to
8 CPUs and 8 GB, settled-result memo off. The images are built from their
commits' Dockerfile (profile-guided): 0.1.8-rc2's corpus commit `dc5a0c2d`,
and dev `3f054605`. The other releases below are their published images.

## Why two runs on different hosts do not compare

The full corpus ran on this box with dev, and its totals were set beside
the banked 0.1.8-rc2 run, taken on another host. Over the 2,749 cases both
runs hold, the median case took 3.10 times as long on Pintail and 3.09
times as long on MySQL. Both used the `mysql:8.4` image; the patch release
of the earlier one was not recorded. Two engines slowing by the same factor
points at the host, not at Pintail. 1,325 cases (1,287 distinct statements) still read more than 1.5
times and 5 ms slower, so those ran again on one box.

## The two builds on one box

Every statement ran on both builds in turn, the order alternating, one
warmup and three timed runs each.

| | 0.1.8-rc2 | dev |
|---|---:|---:|
| sum of 1,287 medians | 120.1 s | 118.1 s |
| median ratio, dev to rc2 | | 1.00 |
| over 1.5x and 5 ms faster | | 20 |
| over 1.5x and 5 ms slower | | 15 |

The slower ones, and 104 more whose fastest run was over 1.2x and 5 ms
slower, ran nine more times: five stayed over the line. Those five then ran
nine times on every release candidate, and again beside 0.1.7:

| statement | 0.1.7 ms | rc2 ms | dev ms | since |
|---|---:|---:|---:|---|
| `LEFT JOIN`, `WHERE u.id IN (2, 8)`, `COUNT(o.id)` per `u.id` | 4.9 | 4.6 | 74.0 | rc3 |
| `LEFT JOIN` with a date condition in `ON`, `COUNT(o.id)` per `u.id` | 87.7 | 84.3 | 181.8 | rc3 |
| `SELECT note .. UNION SELECT note ..`, 100,000 rows a branch | 5.2 | 6.6 | 19.2 | rc3 |
| `COUNT` over a `UNION ALL` of the same column | 5.7 | 5.7 | 15.0 | rc3 |
| inner join, `WHERE u.id = 2 OR u.id = 3` | 13.7 | 12.4 | 22.2 | not settled: 14.6 against 11.8 in the run before |

The first two read the whole right side to decide whether to count its rows
per key instead of joining, decline, and then run the join. The next two
copy a text column once per branch, so that an ENUM reads as text above a
set operation, as in MySQL.

## Answers

Of the 4,438 cases, none differs from MySQL at scale 1. Four differ at
scale 10,000. Two take a value from a window ordered by a column of
repeated values, where any row of the tie is right: with each returned id
replaced by its row's order key, all 100,000 and 80,000 rows are equal. Two
are differences, and the same in 0.1.7: `FORMAT` with a decimals argument
past 32 bits, and `EXTRACT(MINUTE FROM '2001000001-01-01T')`.

The corpus compares numbers rounded to four decimals, so it does not see a
difference past the fourth.
