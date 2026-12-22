# Replaying six prepared lookups until 0.1.8-rc4 times out (2026-12-22)

`point-lookup-shapes.md` measured these statement shapes on idle tables of a
few million rows, where most take milliseconds. That did not explain the
timeouts a deployed 0.1.8-rc4 showed. Here the released rc4 binary and `dev`
(`42d425e9`) mirror the same larger MySQL 8.4 source and answer the same
prepared statements, one condition changed at a time.

## Result

| shape | rc4 timed out | dev timed out | standing |
|---|---|---|---|
| 1. `COUNT(*)` over a derived id list | no | no | timeout not reproduced |
| 2. the same list joined back by id | yes, 1 of 6 and 0 of 9 at 32 clients | yes, 4 of 8, 4 of 9, 5 of 8 and 0 of 8 at 32 clients | still fails |
| 3. `a = (subquery) OR b = (subquery)` | yes, 3 of 6 and 0 of 9 at 32 clients | yes, 4 of 8, 4 of 9, 4 of 8 and 0 of 8 at 32 clients; 1 of 3 at 8 clients while another database was copied | still fails |
| 4. text equality, `ORDER BY` datetime, `LIMIT`, wide rows | yes, 14 of 15 at 32 clients, and most runs at 8 | no; a very frequent key once, 1 of 32 at 32 clients | rc4's cause found and fixed |
| 5. `GROUP BY` with `ANY_VALUE` over a join | no | no | timeout not reproduced |
| 6. `COUNT(DISTINCT id)` with `IN` and `BETWEEN` | no | no | timeout not reproduced |

The limit was 30 s (`max_execution_time`). Several fractions in one cell are
separate runs. Groups are small, 2 to 9 statements per shape and run, so
they show that a timeout happens, not how often.

**Cause of shape 4.** rc4 executed a statement at PREPARE, with NULL for each
parameter, to describe its columns. `text_col = NULL` names nothing to look
up, so PREPARE read the whole wide table; the EXECUTE that followed used the
side index. `dev` describes a statement without running it. Milliseconds,
one client, two runs, on a new connection:

| shape | rc4 PREPARE | rc4 EXECUTE | dev PREPARE |
|---|---|---|---|
| 1 | 379 / 285 | 330 / 263 | 3.3 |
| 2 | 248 / 224 | 349 / 265 | 3.4 |
| 3 | 3,027 / 2,186 | 6,231 / 4,491 | not split |
| 4 | 19,007 / 15,629 | 7.3 / 5.9 | not split |
| 4, frequent key | 15,168 / 13,942 | 618 / 596 | not split |
| 5 | 380 / 268 | 537 / 422 | not split |

The dev column is short because the server was killed during that run (see
Memory). A build of dev plus the experiment below, whose PREPARE path is
dev's, took 1.4 to 20 ms for every shape.

rc4's full scans at PREPARE also slow whatever runs beside them. Shape 3 paid
the scan twice, at PREPARE and at EXECUTE; the second remains on dev.

## Setup

- One 8-vCPU, 16 GB box (AMD EPYC, KVM) holding MySQL 8.4 (3 GB buffer pool,
  ROW binlog, MINIMAL metadata), the client and Pintail. Pintail ran in a
  container limited to 4 GB, the compose default, which gives the side-index
  cache 512 MB and leaves a mirror of about 7 GB larger than the page cache.
- Invented schema: `events`, `call_log`, `page_views` 24M rows each,
  `messages` 10M rows of about 1.2 KB (text and JSON), `accounts` 500k. MySQL
  had an index for every lookup. rc4's data directory was copied for dev.
- Conditions: idle; 100 change bursts over all large tables after ALTERs had
  given each a schema history; a steady write flow; two clients of grouped
  reads beside; a second database being copied; a cold start with the page
  cache dropped; a 1 GB limit.
- All shapes ran mixed, parameters varying per statement. With fewer than 100
  statements, "p99" is the maximum. Statements refused with "too many
  concurrent queries" are in the percentiles.
- Answers were compared with MySQL's, one client: in the first cold run of
  each build and again after the change burst. No difference in either.

## Timings

Shape at 8 clients, mixed, seconds, p50 / max, on the conditions after the
schema changes:

| shape | condition | rc4 | dev |
|---|---|---|---|
| 1 | memtable, writes, analytics, copy, cold | 1.0 - 2.4 / 2.9 | 0.4 - 3.3 / 4.6 |
| 2 | same | 2.1 - 4.5 / 7.9 | 7.6 - 27.4 / 29.8 |
| 3 | same | 17.1 - 30.4 / 30.4 | 14.3 - 29.4 / 30.7 |
| 4 | same | 30.0 - 30.3 / 30.4, all 15 timed out | 1.4 - 12.7 / 12.7 |
| 4, frequent key | same | 30.0 - 30.5 / 30.5, all 11 timed out | 6.8 - 16.6 / 22.1 |
| 5 | same | 3.7 - 8.8 / 8.8 | 5.3 - 16.7 / 16.7 |
| 6 | same | 0.9 - 8.6 / 8.6 | 0.01 - 20.2 / 20.2 |

Shape 2 is slower on dev than on rc4 under this mix. The clients are a closed
loop, so statements that stop timing out make room for more of the others;
this does not separate that from a regression in shape 2.

MySQL, same mix at 8 clients before the schema changes, p50 / max in
milliseconds: 1: 15 / 41; 2: 14 / 49; 3: 37 / 140; 4: 14 / 46; 4 with a
frequent key: 16 / 123; 5: 218 / 480; 6: 3,340 / 5,429.

Alone, one client, warm, 4 GB, before the schema changes, p50 in
milliseconds:

| shape | rc4 | dev |
|---|---|---|
| 1 | 18 | 20 |
| 2 | 100 | 115 |
| 3 | 7,165 | 1,540 |
| 4 | 15,621 (PREPARE included) | 10 |
| 4, frequent key | 18,567 (PREPARE included) | 2,461 |
| 5 | 439 | 537 |
| 6 | 42 | 69 |

So on dev what times out is not a slow statement but the mix. The
interruption line of a shape 2 timeout at 32 clients shows the time in the
scan (30.5 of 30.5 s) for 1,760 of 54,453 blocks read and 33 rows. The mix
needs more side-index postings than the cache holds (twelve bytes a row per
looked-up column, 288 MB for each 24M-row column), so lookups on different
columns evict each other, and the block reads go to disk. The split between
the two was not measured, nor was a larger memory limit.

## Memory

- At a 1 GB limit rc4 and dev were both killed by the kernel at the start of
  the mix.
- At 4 GB dev was killed once (4.17 GB anonymous), seconds after a start that
  applied an hour of queued changes while queries ran. It did not happen
  again in later starts with less or nothing queued. Cause not established
  here.

## An experiment that was not kept

Shape 3 reads by a union of two side-index lookups, one per column, with
postings of eight bytes a row so that both columns fit the cache, and a fused
grouped join (shape 5) hands its text keys to the probe scan. All three were
in the build measured. Same statements, fixed count, one replica, order dev,
experiment, experiment, dev; two runs added together, 16 statements per shape:

Finished / timed out / refused:

| shape | dev, 8 clients | experiment, 8 | dev, 32 clients | experiment, 32 |
|---|---|---|---|---|
| 1 | 16 / 0 / 0 | 16 / 0 / 0 | 15 / 0 / 1 | 16 / 0 / 0 |
| 2 | 16 / 0 / 0 | 13 / 3 / 0 | 8 / 5 / 3 | 16 / 0 / 0 |
| 3 | 16 / 0 / 0 | 16 / 0 / 0 | 9 / 4 / 3 | 15 / 0 / 1 |
| 4 | 16 / 0 / 0 | 16 / 0 / 0 | 13 / 0 / 3 | 16 / 0 / 0 |
| 4, frequent key | 16 / 0 / 0 | 16 / 0 / 0 | 10 / 1 / 5 | 13 / 0 / 3 |
| 5 | 16 / 0 / 0 | 16 / 0 / 0 | 11 / 0 / 5 | 13 / 0 / 3 |
| 6 | 16 / 0 / 0 | 16 / 0 / 0 | 15 / 0 / 1 | 14 / 0 / 2 |
| all | 112 / 0 / 0 | 109 / 3 / 0 | 81 / 10 / 21 | 103 / 0 / 9 |
| wall, s | 49.4 + 50.1 | 51.8 + 52.4 | 32.6 + 22.2 | 25.9 + 25.6 |

p50 / p99 in seconds, first run then second:

| shape | dev, 8 clients | experiment, 8 | dev, 32 clients | experiment, 32 |
|---|---|---|---|---|
| 1 | 1.5 / 3.4, 0.7 / 4.0 | 1.5 / 4.2, 0.9 / 3.5 | 11.7 / 14.5, 0.6 / 0.8 | 1.2 / 2.9, 1.2 / 1.8 |
| 2 | 14.0 / 25.1, 14.3 / 19.2 | 20.0 / 30.2, 21.2 / 32.6 | 30.2 / 31.6, 22.1 / 22.1 | 24.2 / 25.9, 24.4 / 25.5 |
| 3 | 14.5 / 25.0, 6.2 / 10.1 | 9.3 / 14.4, 10.6 / 14.0 | 30.2 / 31.6, 21.4 / 21.5 | 13.6 / 25.3, 24.4 / 25.1 |
| 4 | 5.4 / 6.0, 3.7 / 7.1 | 4.1 / 6.3, 5.1 / 6.7 | 15.3 / 23.6, 3.6 / 7.8 | 23.8 / 25.1, 16.3 / 25.0 |
| 4, frequent key | 5.1 / 8.2, 5.9 / 9.2 | 7.7 / 9.3, 8.0 / 12.1 | 17.4 / 30.2, 17.5 / 19.9 | 19.5 / 25.2, 11.2 / 23.6 |
| 5 | 5.5 / 9.7, 4.5 / 10.1 | 6.7 / 10.7, 2.7 / 10.2 | 24.1 / 24.2, 18.6 / 21.4 | 8.9 / 25.3, 9.1 / 24.9 |
| 6 | 2.8 / 5.9, 15.3 / 20.0 | 4.8 / 8.4, 4.6 / 5.8 | 15.8 / 20.5, 13.9 / 21.4 | 3.1 / 12.7, 8.7 / 20.9 |

Shape 3 alone fell from 2.2 - 3.0 s to 66 - 106 ms (p50, one client). In the
mix it is not a clear gain: at 32 clients the first dev run timed out ten
times and the second not once, a wider spread than the difference between
the builds, and at 8 clients the experiment added three shape 2 timeouts. It
was left out of 0.1.8.

A later measurement of shape 2 at 32 clients put about 15.5 s of its 17.7 s
median in waiting for the shared scan pool, in sixteen rounds a statement,
against about 0.3 CPU-seconds of decoding. Postings rebuilds were not its
main cost in that run.
