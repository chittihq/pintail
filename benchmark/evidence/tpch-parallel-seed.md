# TPC-H seeding over parallel connections

`benchmark/workloads/tpch-v1/seed.ts` used to send every batch through one
connection, with every secondary index maintained row by row. At scale 1 the
lineitem and orders keys are random with respect to the primary key, so the
secondary B-trees outgrow the buffer pool and each insert turns into random
I/O; the rate falls the further the load gets.

The seeder now:

- generates in the same single ordered pass over the seeded PRNG (so every
  value is unchanged), but hands each finished batch to whichever of eight
  connections is idle, so MySQL parses and inserts on several cores while
  the next batch is built (at most one batch queued per connection);
- drops the non-unique secondary indexes before the load and adds them back
  afterwards, one `ALTER TABLE` per table in the original key order, tables
  side by side, so each index is one sort instead of millions of random
  inserts. The table definitions read exactly as before;
- opens every extra connection through the caller, which sets
  `sql_log_bin=0` on it, so the load stays out of the binlog as before.

## Measured

An 8-vCPU box (AMD EPYC, KVM), MySQL 8.4 in docker with the binlog flags
`run-tpch.ts` uses, the seeder driven directly with `sql_log_bin=0`,
seed 42. Old and new runs interleaved at ci scale.

| scale | seeder | runs (ms) | median |
|---|---|---|---|
| 0.01 (ci) | old, one connection | 1,799 / 2,165 / 1,799 | 1,799 ms |
| 0.01 (ci) | new, 8 connections, deferred indexes | 968 / 1,067 / 592 | 968 ms |
| 1 (sf1) | new, 8 connections, deferred indexes | 48,290 (an earlier session on the same box: 49,553) | ~49 s |
| 1 (sf1) | old, one connection | not finished; see below | > 35 min |

The old seeder at scale 1 was not run to completion. It ran for a fixed ten
minutes and the highest order key it had inserted was sampled each minute:

| minute | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
|---|---|---|---|---|---|---|---|---|---|---|
| orders inserted | 389k | 471k | 516k | 556k | 592k | 626k | 659k | 692k | 724k | 755k |

After ten minutes it had 755,000 of 1,500,000 orders (3,020,000 line
items), and its rate was still falling (45k orders in minute 3, 31k in
minute 10). Holding the last rate constant gives at least 24 more minutes,
so the old seeder takes more than 35 minutes at scale 1 on this box; that is
a lower bound, because the rate only drops as the indexes grow. An earlier
session on the same box ran the parallel inserts with indexes maintained
during the load (8 connections, no deferral): 1,886,615 ms. The deferred
index build is most of the win; the connections make the remaining load
CPU-bound on several cores instead of one.

Rebuilding the secondary indexes after the load takes about 18 s of the
~49 s at scale 1.

## Same database

For every run, per table: `COUNT(*)`, `CHECKSUM TABLE` and a hash of
`SHOW CREATE TABLE`, plus a SHA-256 of
`mysqldump --order-by-primary --skip-dump-date --compact --set-gtid-purged=OFF tpch`.

- ci: all six runs (three old, three new) give identical counts, checksums
  and definitions per table, and the same dump hash.
- sf1: the new seeder's counts, checksums, definitions and dump hash equal
  those of a database seeded by the old seeder at scale 1 (6,000,749 line
  items, 1,500,000 orders, 800,000 partsupp, 200,000 part, 150,000 customer,
  10,000 supplier).
- The binlog position and executed GTID set are the same before and after
  every seed: nothing from the load reaches the binlog.

## End to end

`bun benchmark/run-tpch.ts --profile ci` with the new seeder on the same
box: seeded in 636 ms (secondary indexes rebuilt in 187 ms), the replica
copied the seeded tables and reached `streaming`, and all four queries
were byte-exact against MySQL (PASS).
