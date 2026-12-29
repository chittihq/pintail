# Q05 join qualification

The unchanged SF1 Q05 query is qualified against live MySQL, with settled-result
memoization disabled. This is a warm-cache result for the deterministic
TPC-H-derived fixture, not a one-second promise for arbitrary joins or larger
scale factors. The separate eight-query fixture contains 20,000,000 rows.

## 0.1.10 release requalification

This evidence was re-run for the 0.1.10 stable release. The baseline is the
previous stable release, tag `v0.1.9` (tag object
`b5e4e49cbdcfe1ddde077167ed290303b4cfe4c3`, commit
`f5df6a8371fc5944b9431ab535436bb8c3d56006`). The candidate is the 0.1.10
release tree (`d276017ac8d9128966491dbae08b1647d71d4137`); the commits after
it change evidence and docs only. Both releases contain the Q05 join change
this file first qualified, so this pair measures what every engine change
between the two releases did to it. It does not isolate any single commit.

**Result: no query is slower by the rule**: not Q05 or the other TPC-H
queries, not Q1 to Q8 of the 20M benchmark, and not `COUNT(*)` at 1 to 16
clients. **Planning a statement costs 3 to 16 microseconds more** in 0.1.10;
see *Planning time*. Three readings of a single pass were slower and did not
repeat. They are given below beside the pass that contradicts them.

Both TPC-H executables are plain release builds (not profile-guided) from
clean detached checkouts, each with its own target directory and the same
prebuilt dashboard, built with rustc 1.99.0, which both trees pin. Their
SHA-256 digests are `0a03b90b…` for the baseline and `f8370f78…` for the
candidate. The raw reports record them in full.

### Configuration and host

**These numbers are not comparable with the 0.1.9 tables below.** Everything
ran on one 16-vCPU cloud host (31 GiB of RAM, `/dev/kvm` present). The host
names its processor only "AMD EPYC"; `/proc/cpuinfo` gives cpu family 26,
model 68. Compare the two arms only within each table. The Pintail server of
the TPC-H part ran as a native process and the harness MySQL 8.4 source in a
container beside it, one workload after another.

Limits, buffer pool, fixture, queries and the wait for background work are
those of the 0.1.9 study: a 4 GiB query-memory ceiling, a 4 GiB
`innodb_buffer_pool_size`, 16 GiB and 32 GiB of spill for the matched
comparison and the default 1 GiB and 8 GiB for the target, and before every
replay three consecutive 10-second windows with at most 0.5 s of server CPU
and no segment or manifest file changed. Both arms met that after 40 s at
every start.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable, and each arm ran on a copy of its own. Every
measurement was made twice in both arms: the four queries in the order
baseline, candidate, baseline, candidate, the target twice on the baseline and
then twice on the candidate.

**Other guests of the machine took part of the host's time, and that moved
the figures of both releases.** The host was chosen because it lost at most
0.4% in a test before the study, and it did not stay that quiet. Averages over
the parts of the study, from the whole-host
[load samples](q05-join-qualification/rel-0.1.10-host-load.json) taken every
15 seconds, with the largest sample in brackets: TPC-H 0.4% (2.6%), first
alternating run 1.5% (13%), second 0.6% (3.6%), first concurrency run 4.8%
(38%), second 0.9% (7.7%), first harness pair 3.8% (20%), reversed pair 1.6%
(20%). The host's own processes used 14% of one logical CPU on average during
the TPC-H part. Many other hosts were refused before anything was measured on
them, because their processor was another one or other guests took more of
their time.

### Measured TPC-H results (retained replica)

Medians of three runs after one warmup, in ms:

| Query | v0.1.9 | 0.1.10 | v0.1.9 again | 0.1.10 again |
|---|---:|---:|---:|---:|
| q01-pricing-summary | 131.44 | 104.96 | 163.45 | 110.03 |
| q03-shipping-priority | 56.65 | 58.06 | 97.76 | 60.77 |
| q05-local-supplier-volume | 144.91 | 222.93 | 207.35 | 231.88 |
| q10-returned-item-reporting | 185.78 | 248.15 | 273.08 | 265.98 |

All 24 answers of the first pass and all 24 of the second matched MySQL
exactly, with identical answer and SQL hashes in both arms. **In the first
pass Q05 read slower in 0.1.10, 223 against 145 ms, and the three samples of
the two arms do not overlap** (196 to 231 against 129 to 154 ms). In the second
pass they do (214 to 255 against 181 to 300 ms). Over both passes the samples
overlap on every query, so by the rule no change is claimed for any. The
target below, with sixty samples of Q05 in all, does not show the difference.

Q05 with the default spill limits, fifteen samples after two warmups, all
exact (answer SHA-256 `917d70a3…`, the same as the original study's):

| Q05, fifteen samples | Median ms | p95 ms |
|---|---:|---:|
| 0.1.10, target of record | **222.94** | **384.10** |
| 0.1.10, repeated | 225.92 | 354.57 |
| v0.1.9 | 251.16 | 381.54 |
| v0.1.9, repeated | 221.26 | 353.72 |

Every sample is far under one second, and the medians of the two releases do
not differ by more than those of v0.1.9 alone.

The `EXPLAIN ANALYZE` profiles are the same in both arms: 37 of 37 fact
segments read, 1,588 of 2,784 fact blocks decoded, 170,678 fact rows emitted,
6,869 joined rows, 5 output rows, no spill. The segment format did not change
between the releases and neither arm rewrote its copy.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.10-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.10-tpch-candidate.json),
[repeated baseline](q05-join-qualification/rel-0.1.10-tpch-baseline-repeat.json)
and
[repeated candidate](q05-join-qualification/rel-0.1.10-tpch-candidate-repeat.json)
four-query replays, and the target on
[the candidate](q05-join-qualification/rel-0.1.10-q05-target.json)
([repeated](q05-join-qualification/rel-0.1.10-q05-target-repeat.json)) and
[the baseline](q05-join-qualification/rel-0.1.10-q05-target-baseline.json)
([repeated](q05-join-qualification/rel-0.1.10-q05-target-baseline-repeat.json)).

### 20M comparison

These figures come from the same host. Each engine container was limited to
eight CPUs and 8 GiB, and Pintail's query-memory ceiling was 4 GiB. The two
images are what each tree's own Dockerfile builds by default, both
profile-guided and compiled with rustc 1.97.1.

#### Alternating rounds on merged tables

This is the comparison of record, made as for 0.1.9. Four servers ran side by
side, **two of each release**, each on a replica it had copied itself from the
same MySQL source, with settled-result memoization disabled. All four had
merged their fact table to the same 107 segments, and no count changed during
the rounds. In each of 16 rounds every query ran on each server in turn, two
warmups and fifteen samples over HTTP and the same over the MySQL protocol;
the order of the servers rotated every round. The second run followed about 80
minutes after the first. The first server of 0.1.10 had by then copied its
replica anew from the source, because of the setup of the third release tree
described under *Clients*.

A round ratio is 0.1.10 over 0.1.9, each the mean of its two servers' medians.
The rule is that of the 0.1.9 study. A query counts as slower when the median
of its round ratios is above 1.10 and 0.1.10 is slower in at least three
quarters of the rounds. A smaller difference is claimed only when, in both
runs, all four ratios between single servers of the two releases lie on one
side of 1 and further from it than the ratios between two servers of the same
release.

| Query (HTTP) | v0.1.9 median ms | 0.1.10 median ms | Median of round ratios | Rounds slower | Second run: ratio | Rounds slower | Same release, two servers (both runs) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.58 | 0.58 | 1.01 | 8 of 16 | 1.04 | 11 of 16 | 0.96–1.09 |
| Q2: Filtered count | 2.28 | 2.27 | 1.01 | 8 of 16 | 1.03 | 9 of 16 | 0.95–1.04 |
| Q3: Group by status | 9.85 | 9.90 | 0.98 | 7 of 16 | 0.96 | 3 of 16 | 0.96–1.07 |
| Q4: Region × status breakdown | 14.93 | 14.65 | 0.99 | 7 of 16 | 1.02 | 10 of 16 | 0.99–1.06 |
| Q5: Monthly revenue (2023) | 13.25 | 13.54 | 1.01 | 9 of 16 | 0.98 | 4 of 16 | 0.97–1.00 |
| Q6: Top 10 spenders | 22.89 | 23.06 | 1.01 | 9 of 16 | 1.04 | 8 of 16 | 0.99–1.04 |
| Q7: Regional analytics | 39.04 | 40.26 | 1.01 | 9 of 16 | 1.02 | 9 of 16 | 0.94–1.02 |
| Q8: Join users + orders | 16.75 | 16.79 | 1.01 | 10 of 16 | 0.98 | 7 of 16 | 0.97–1.01 |

**No query is slower by the rule in either run, and no smaller difference is
claimed for any.** Over both runs the HTTP ratios lie between 0.955 and 1.042.
Over the MySQL protocol they lie between 0.96 and 1.05 in the first run and
between 0.97 and 1.08 in the second. The 1.08 is Q6, slower in 12 of 16
rounds and below the limit of 1.10; in the first run it reads 0.99, slower in
8 of 16.

At 16 concurrent clients on the mixed workload the servers of 0.1.9 completed
199 to 282 queries per second and those of 0.1.10 189 to 290, without errors.
All answers were equal between the servers before the rounds began.

The raw samples are in
[the first run](q05-join-qualification/rel-0.1.10-alternating-a.jsonl) and
[the second](q05-join-qualification/rel-0.1.10-alternating-b.jsonl).

#### Clients

The concurrency track of `benchmark/run.ts` ran on the same four servers in
alternation: 5 s a block, memo disabled, the order rotated every round.
Queries per second, medians of the rounds; two servers per release:

| Workload | Clients | v0.1.9 | 0.1.10 | Median of round ratios | Rounds lower |
|---|---:|---:|---:|---:|---:|
| `COUNT(*) AS cnt`, first run | 1 | 1,722 / 1,773 | 1,539 / 1,532 | 0.96 | 5 of 8 |
| | 4 | 3,418 / 3,698 | 3,754 / 3,792 | 1.02 | 4 of 8 |
| | 8 | 5,505 / 5,169 | 5,958 / 4,920 | 1.04 | 2 of 8 |
| | 16 | 6,575 / 6,625 | 5,295 / 6,334 | **0.89** | 6 of 8 |
| `COUNT(*) AS cnt`, second run | 1 | 1,880 / 1,885 | 1,828 / 1,860 | 0.99 | 11 of 20 |
| | 8 | 6,103 / 5,753 | 6,230 / 6,265 | 1.06 | 4 of 20 |
| | 16 | 7,467 / 7,112 | 7,396 / 7,429 | **1.00** | 11 of 20 |
| Mixed Q2–Q8, first run only | 1 | 43.9 / 43.2 | 41.4 / 44.1 | 0.99 | 4 of 8 |
| | 4 | 59.5 / 59.8 | 73.1 / 69.0 | 1.10 | 2 of 8 |
| | 8 | 128.1 / 121.0 | 122.1 / 107.4 | 0.97 | 5 of 8 |
| | 16 | 214.6 / 187.7 | 186.0 / 208.4 | 1.02 | 2 of 8 |

**The two releases are level on `COUNT(*)` at 16 clients.** In the first run
0.1.10 completed 11% fewer. Other guests took between 0.3% and 16% of the
host's time in the rounds of that run, and the figures of both releases followed
it: at 16 clients a block that lost at most 1.4% completed 6,900 to 7,700 queries
per second, and one that lost 14% or more between 1,800 and 3,600.

The run was therefore repeated, with a rule written down after the first run
and before the second: exactly 20 rounds; a round counts at a client count when
each of its blocks lost at most 2.0%; slower means a median ratio below 0.909
and 0.1.10 lower in three quarters of the counted rounds. The table gives all
20 rounds. In the counted ones the ratio is 0.98 with one client (18 rounds,
lower in 11), 1.07 with 8 (11 rounds, lower in 2) and 0.99 with 16 (11 rounds,
lower in 7; 7,739 and 7,469 queries per second on the servers of v0.1.9, 7,565
and 7,587 on those of 0.1.10). There were no errors.

A fifth server ran in the second run, built from a tree between the two
releases (`0dd551f0`), to name the change if there had been a loss. It
completed 1,834, 6,158 and 7,234 queries per second. A first attempt to add it
ended before any measurement: it had been given a copy of another server's
replica, both used the same server id at the source, and one lost its stream.
It then copied a replica of its own, and so did the first server of 0.1.10.

The raw samples are in
[the first run](q05-join-qualification/rel-0.1.10-clients.jsonl) and
[the second](q05-join-qualification/rel-0.1.10-clients-third-arm.jsonl).

#### Spellings of `COUNT(*)`

The 0.1.9 study found that the speed of this statement over HTTP depends on
its spelling. The same ten spellings on the same four servers, eight rounds,
in queries per second at 16 clients:

| Statement | v0.1.9 | 0.1.10 | Ratio |
|---|---:|---:|---:|
| `COUNT(*) AS cntx` | 7,204 | 7,348 | 1.02 |
| `COUNT(*) AS n` | 7,264 | 7,515 | 1.03 |
| `COUNT(*) AS total` | 7,008 | 7,252 | 1.03 |
| `COUNT(*) cnt` | 7,240 | 7,496 | 1.04 |
| `COUNT(*) AS rows_in_all` | 8,029 | 8,330 | 1.04 |
| `COUNT(*) AS c` | 7,103 | 7,394 | 1.04 |
| `COUNT(*) AS cnt` | 7,119 | 7,508 | 1.05 |
| `COUNT(*)` | 8,775 | 9,293 | 1.06 |
| `count(*)` | 6,988 | 7,428 | 1.06 |
| `COUNT(*) AS order_count` | 6,834 | 7,464 | 1.09 |
| **Mean of the ten** | **7,356** | **7,703** | **1.05** |
| `SELECT 1`, for comparison | 7,630 | 7,879 | 1.03 |

0.1.10 completes more on every spelling, 4.7% more on average, and the
benchmark's own spelling is not behind the others as it was in 0.1.9's study.
`SELECT 1` gains 3.3%. With one client the mean of the ten medians is the same
in both releases (ratio 1.00). The samples are in the
[spelling report](q05-join-qualification/rel-0.1.10-count-spellings.json).

#### Planning time

The time of an `EXPLAIN` over the MySQL protocol, measured as in the 0.1.9
study: 10,000 runs a server and pass, every text different so that no kept
plan answers, on the profile-guided binaries, two servers per release, two
passes. Medians in microseconds, both servers:

| Statement | First pass v0.1.9 | First pass 0.1.10 | Second pass v0.1.9 | Second pass 0.1.10 |
|---|---:|---:|---:|---:|
| `SELECT COUNT(*)` | 52.5 / 54.0 | 56.1 / 53.8 | 49.0 / 49.7 | 53.5 / 51.0 |
| `SELECT COUNT(*)`, executed | 95.3 / 93.8 | 100.7 / 102.2 | 82.8 / 84.4 | 92.8 / 89.5 |
| no `ORDER BY` | 58.8 / 60.2 | 59.4 / 61.6 | 51.6 / 53.9 | 53.4 / 57.0 |
| `ORDER BY` alias | 65.8 / 66.9 | 68.6 / 69.7 | 58.6 / 58.7 | 61.6 / 62.2 |
| `ORDER BY` qualified name | 71.5 / 68.0 | 71.4 / 71.5 | 60.8 / 59.5 | 60.8 / 65.5 |
| `ORDER BY` position | 65.1 / 67.6 | 67.3 / 68.1 | 53.9 / 56.9 | 59.1 / 61.9 |
| grouped join, no `ORDER BY` | 97.6 / 96.5 | 100.4 / 104.5 | 79.5 / 80.1 | 88.9 / 89.7 |
| grouped join, `ORDER BY` alias | 109.3 / 107.6 | 110.7 / 115.9 | 88.7 / 95.1 | 101.8 / 101.0 |
| grouped join, `ORDER BY` qualified name | 111.0 / 104.9 | 116.6 / 113.2 | 88.7 / 94.7 | 94.1 / 99.8 |
| grouped join, `ORDER BY` position | 105.5 / 105.3 | 118.0 / 114.2 | 87.1 / 91.7 | 100.3 / 100.4 |
| `GROUP BY YEAR(d)`, no `ORDER BY` | 71.4 / 68.2 | 72.8 / 72.1 | 56.8 / 58.2 | 62.3 / 64.0 |
| `GROUP BY YEAR(d) ORDER BY YEAR(d)` | 83.9 / 79.1 | 86.8 / 84.9 | 67.3 / 71.9 | 72.3 / 74.7 |
| six keys, no `ORDER BY` | 101.7 / 98.1 | 100.3 / 98.1 | 85.6 / 85.7 | 90.5 / 88.8 |
| six keys, eight `ORDER BY` terms | 134.9 / 135.0 | 141.3 / 143.9 | 112.5 / 117.8 | 128.3 / 134.2 |

**0.1.10 takes longer to plan.** On four statements the difference is clear of
that between two servers of one release in both passes:

- `SELECT COUNT(*)`, executed: 7 and 8 µs more (7% and 9%)
- `ORDER BY` alias: 3 and 3 µs (4% and 6%)
- grouped join, `ORDER BY` position: 11 and 11 µs (10% and 12%)
- six keys, eight `ORDER BY` terms: 8 and 16 µs (6% and 14%)

On four more both servers of 0.1.10 are slower than both of v0.1.9 in both
passes, by less than that condition asks for. On the other six it does not hold
in both. The cause was not looked for. Next to queries that take milliseconds
none of this is measurable, and the spellings above do not show it. The blocks
and the full texts are in the
[planning report](q05-join-qualification/rel-0.1.10-planning.json).

#### Grouped queries over a table being written

0.1.10 changed how a grouped query folds the rows of a table that is being
written. On the same four servers, a writer inserted one row and updated
another at the source, over and over with 50 ms in between. Each query ran on each server in
turn, two warmups and nine samples, for 16 rounds. "Rows" returns the groups,
"counted" counts them and adds up their sums in an outer query. Medians in ms,
two servers per release:

| Query | v0.1.9 | 0.1.10 | Median of round ratios | Rounds slower |
|---|---:|---:|---:|---:|
| 10,000 groups, rows | 22.9 / 24.1 | 23.5 / 23.2 | 1.00 | 8 of 16 |
| 10,000 groups, counted | 16.5 / 16.9 | 16.8 / 16.3 | 1.00 | 7 of 16 |
| 100,000 groups, rows | 32.0 / 32.6 | 31.3 / 31.1 | 0.99 | 7 of 16 |
| 100,000 groups, counted | 26.8 / 25.0 | 25.3 / 25.3 | 1.01 | 9 of 16 |

No change is claimed. Before the writer began and after it had stopped, once
every replica held the source's rows, the answers of all four servers were
compared with MySQL's and were equal. Over HTTP a query returns at most 10,000
rows, so the 100,000 groups were compared by their number and sums and not row
by row. The counted queries saw every group while the table was written.
v0.1.9 can leave groups out when a part of such a fold outgrows the memory of
the statement. That did not happen here, where a statement may use 4 GiB, so
this measurement does not test the correction. The samples and comparisons are
in the [report](q05-join-qualification/rel-0.1.10-written-table.jsonl).

#### The two harness pairs

`bun run benchmark/run.ts` ran four times: baseline, candidate, then candidate,
baseline. Medians of the memo-disabled engine track in ms, fifteen samples
after two warmups:

| Query | First pair v0.1.9 | First pair 0.1.10 | Change | Reversed pair v0.1.9 | Reversed pair 0.1.10 | Change |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.94 | 0.81 | −13.8% | 0.80 | 0.54 | −32.5% |
| Q2: Filtered count | 2.36 | 2.91 | +23.3% | 2.26 | 2.20 | −2.6% |
| Q3: Group by status | 12.70 | 23.38 | +84.1% | 11.68 | 11.15 | −4.5% |
| Q4: Region × status breakdown | 15.84 | 45.53 | +187.4% | 23.98 | 11.77 | −50.9% |
| Q5: Monthly revenue (2023) | 9.05 | 25.08 | +177.1% | 11.04 | 9.23 | −16.4% |
| Q6: Top 10 spenders | 31.75 | 53.18 | +67.5% | 23.83 | 26.44 | +10.9% |
| Q7: Regional analytics | 31.87 | 66.71 | +109.3% | 35.75 | 27.79 | −22.3% |
| Q8: Join users + orders | 21.12 | 23.31 | +10.4% | 17.86 | 14.20 | −20.5% |

**The two pairs contradict each other.** In the first, 0.1.10 is slower on
seven of eight queries, by up to 187%; in the reversed pair it is faster on
seven of eight. ClickHouse, whose image, data and settings did not change, was
10% to 89% slower beside 0.1.10 in the first pair, and other guests took 6.4%
of the host's time on average during that run, 20% at most, against 2.2%
during the run of v0.1.9. The first pair therefore says nothing about the
releases. The alternating rounds, where both meet the same moments, decide.
Q1 on its own completed 3,872 queries per second at 16 clients in 0.1.10 in the
first pair and 5,716 in the second, against 6,009 and 6,639 in v0.1.9; the 20
alternating rounds above do not show that loss.

The fact table was not merged here: it had 194 to 200 segments in all four
runs. Every canonical and novel query matched MySQL, the harness gate passed,
and both engines reported zero concurrency errors at every client count. The
harness PASS covers exact answers and its memo-dashboard speed threshold; it
is not a cross-revision regression gate.

MySQL's reference was measured once on this host before, by a separate run of
the baseline harness, **while builds and loading ran beside it**. Its answers
are what counts; MySQL's times in these four reports, and the speedups over
MySQL computed from them, are not a fair measurement and are not used. The four
checkouts differed from their commits in that one file only, under the
dirty-tree override.

The raw reports are the
[first baseline](q05-join-qualification/rel-0.1.10-eight-query-baseline.json),
[first candidate](q05-join-qualification/rel-0.1.10-eight-query-candidate.json),
[second candidate](q05-join-qualification/rel-0.1.10-eight-query-candidate-repeat.json)
and
[second baseline](q05-join-qualification/rel-0.1.10-eight-query-baseline-repeat.json)
runs.

### Release gate

The release's validation run is separate; it was not repeated here. On the
candidate commit its oracle stage matched all 4,509 fixed-corpus queries
against MySQL 8.4.13, and its E2E stages record 8,479 checks passed with 0
failed, 4 documented-gap warnings and 49 skipped against both MySQL 8.4 and
8.0.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Everything ran on one 16-vCPU, 31 GiB cloud host with a local docker daemon.
  The 20M benchmark still limits each engine container to eight CPUs and 8 GiB.
- The retained replica was built by a copy of the setup half of
  `benchmark/run-tpch.ts`, kept outside the repository, with the candidate
  tree's `seed.ts`, as for 0.1.9. The builds ran while the replica and the
  20M servers were prepared, and nothing was measured then except MySQL's
  reference.
- `benchmark/replay-tpch.ts`, `benchmark/run.ts`, the queries and the MySQL
  driver are the same in both trees. The replays ran the candidate tree's
  copy.
- The first alternating run came before the TPC-H part instead of after it, and
  the source of the TPC-H part stood paused meanwhile.
- The alternating rounds, the clients, the spellings, the planning times and
  the written table were driven by scripts outside the repository, with the
  harness's queries and container limits.
- The clients and the written table are additions. The clients were added
  because a separate benchmark run on another host had read few queries per
  second for `COUNT(*)`, the written table because 0.1.10 changed that path.

## Historical: 0.1.9 release requalification (superseded)

This section records the requalification for the 0.1.9 release, before the
0.1.10 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.9 stable release. The baseline is the
previous stable release, tag `v0.1.8` (tag object
`575948bfc1308555aedb6b817b3104e360df1d28`, commit
`b8d28fd8c7e55ed8c0bd62aa8bbba6ac9a229d6a`). The candidate is the 0.1.9
release tree (`f2997d9d15587ae85bb2865cfcdbde07a1e4e7cd`); the commits after
it change evidence and docs only. Both releases contain the Q05 join change
this file first qualified, so this pair measures what every engine change
between the two releases did to it. It does not isolate any single commit.

**Result: no change in Q05, the other TPC-H queries, or Q2 to Q8 of the 20M
benchmark** by more than a release differs from itself. 0.1.9 is a release of
correctness fixes. The benchmark's Q1, a `COUNT(*)` of half a millisecond, is
slower over HTTP by the rule in one of two runs; see *`COUNT(*)` over HTTP*.

An earlier candidate, `356b4ee5`, was measured the same way before the binding
of `ORDER BY` and of subqueries was corrected. None of its figures is used
here.

Both TPC-H executables are plain release builds (not profile-guided) from
clean detached checkouts, each with its own target directory and the same
prebuilt dashboard, built with rustc 1.99.0, which both trees pin. Their
SHA-256 digests are `f76ef272…` for the baseline and `398b800d…` for the
candidate. The raw reports record them in full.

### Configuration and host

**These numbers are not comparable with the 0.1.8 tables below.** Everything
ran on one 16-vCPU cloud host (31 GiB of RAM, `/dev/kvm` present) whose
processor names itself only "AMD EPYC", as the host of the 0.1.8 study did.
It is about twice as fast: the 0.1.8 release answers Q05 in about 160 ms here
and answered it in about 300 ms there. Compare the two arms only within each
table. The Pintail server ran as a native process and the harness MySQL 8.4
source in a container beside it, one workload after another.

Limits, buffer pool, fixture, queries and the wait for background work are
those of the 0.1.8 study: a 4 GiB query-memory ceiling, a 4 GiB
`innodb_buffer_pool_size`, 16 GiB and 32 GiB of spill for the matched
comparison and the default 1 GiB and 8 GiB for the target, and before every
replay three consecutive 10-second windows with at most 0.5 s of server CPU
and no segment or manifest file changed. Both arms met that after 40 s at
every start.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable, and each arm ran on a copy of its own. To show
how far a build differs from itself, every measurement was made twice in both
arms: the four queries in the order baseline, candidate, baseline, candidate,
the target twice on the baseline and then twice on the candidate.

The host ran nothing else of this study's while measuring. In the whole-host
[load samples](q05-join-qualification/rel-0.1.9-host-load.json), taken every
15 seconds, other processes used 7% of one logical CPU on average during the
TPC-H part and never more than 32%; during the alternating rounds they
averaged 14% and 19%. Time taken by other guests of the machine was at most
0.13% in any sample of the TPC-H part and 0.33% in any of the 20M parts. A
first host was given up before anything was measured, because other guests took
10% to 30% of its time.

### Measured TPC-H results (retained replica)

Medians of three runs after one warmup, in ms:

| Query | v0.1.8 | 0.1.9 | v0.1.8 again | 0.1.9 again |
|---|---:|---:|---:|---:|
| q01-pricing-summary | 76.92 | 69.71 | 74.59 | 71.54 |
| q03-shipping-priority | 48.95 | 47.60 | 53.03 | 48.97 |
| q05-local-supplier-volume | 149.22 | 154.07 | 172.04 | 164.20 |
| q10-returned-item-reporting | 214.48 | 188.76 | 186.12 | 202.59 |

All 24 answers of the first pass and all 24 of the second matched MySQL
exactly, with identical answer and SQL hashes in both arms. On every query the
samples of the two arms overlap, so no change is claimed for any.

Q05 with the default spill limits, fifteen samples after two warmups, all
exact (answer SHA-256 `917d70a3…`, the same as the original study's):

| Q05, fifteen samples | Median ms | p95 ms |
|---|---:|---:|
| 0.1.9, target of record | **158.15** | **184.41** |
| 0.1.9, repeated | 140.19 | 173.65 |
| v0.1.8 | 157.83 | 210.96 |
| v0.1.8, repeated | 162.62 | 236.63 |

Every sample is far under one second. The candidate's two medians differ from
each other by 13%, and the first of them equals the baseline's, so the lower
second one is not claimed as an improvement.

The `EXPLAIN ANALYZE` profiles are the same in both arms: 37 of 37 fact
segments read, 1,588 of 2,784 fact blocks decoded, 170,678 fact rows emitted,
6,869 joined rows, 5 output rows, no spill. The segment format did not change
between the releases and neither arm rewrote its copy.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.9-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.9-tpch-candidate.json),
[repeated baseline](q05-join-qualification/rel-0.1.9-tpch-baseline-repeat.json)
and
[repeated candidate](q05-join-qualification/rel-0.1.9-tpch-candidate-repeat.json)
four-query replays, and the target on
[the candidate](q05-join-qualification/rel-0.1.9-q05-target.json)
([repeated](q05-join-qualification/rel-0.1.9-q05-target-repeat.json)) and
[the baseline](q05-join-qualification/rel-0.1.9-q05-target-baseline.json)
([repeated](q05-join-qualification/rel-0.1.9-q05-target-baseline-repeat.json)).

### 20M comparison

These figures come from the same host. Each engine container was limited to
eight CPUs and 8 GiB, and Pintail's query-memory ceiling was 4 GiB. The two
images are what each tree's own Dockerfile builds by default, both
profile-guided and compiled with rustc 1.97.1.

#### Alternating rounds on merged tables

This is the comparison of record. Four servers ran side by side, **two of each
release**, each on a replica it had copied itself from the same MySQL source,
with settled-result memoization disabled. All four had merged their fact
table to the same 107 segments, and no count changed during the rounds. In
each of 16 rounds every query ran on each server in turn, two warmups and
fifteen samples over HTTP and the same over the MySQL protocol; the order of
the servers rotated every round. The rounds were repeated on the same servers,
stopped in between and started again about 12 minutes later.

A round ratio is 0.1.9 over 0.1.8, each the mean of its two servers' medians.
The rule was fixed before any figure was read. A query counts as slower when
the median of its round ratios is above 1.10 and 0.1.9 is slower in at least
three quarters of the rounds. A smaller difference is claimed only when, in
both runs, all four ratios between single servers of the two releases lie on
one side of 1 and further from it than the ratios between two servers of the
same release.

| Query (HTTP) | v0.1.8 median ms | 0.1.9 median ms | Median of round ratios | Rounds slower | Second run: ratio | Rounds slower | Same release, two servers (both runs) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.50 | 0.53 | 1.05 | 8 of 16 | 1.11 | 12 of 16 | 0.93–1.04 |
| Q2: Filtered count | 2.29 | 2.31 | 0.99 | 7 of 16 | 1.00 | 8 of 16 | 0.97–1.00 |
| Q3: Group by status | 9.75 | 9.91 | 1.00 | 8 of 16 | 0.98 | 3 of 16 | 1.01–1.09 |
| Q4: Region × status breakdown | 13.73 | 13.80 | 0.99 | 6 of 16 | 0.99 | 4 of 16 | 0.97–1.02 |
| Q5: Monthly revenue (2023) | 13.26 | 13.17 | 0.99 | 6 of 16 | 1.01 | 10 of 16 | 0.98–1.01 |
| Q6: Top 10 spenders | 19.62 | 20.22 | 1.01 | 9 of 16 | 0.99 | 4 of 16 | 0.98–1.03 |
| Q7: Regional analytics | 39.76 | 40.58 | 1.03 | 9 of 16 | 0.95 | 6 of 16 | 0.98–1.02 |
| Q8: Join users + orders | 16.78 | 17.42 | 1.03 | 12 of 16 | 0.98 | 7 of 16 | 0.99–1.07 |

**Q1 over HTTP is slower in 0.1.9 by the rule in the second run** (median
ratio 1.107, slower in 12 of 16 rounds) and not in the first (1.052, 8 of 16).
The next section follows it up. **No other query is slower, and no smaller
difference is claimed for any**: Q8 and Q3 over HTTP meet the second condition
in one run each, Q8 slower and Q3 faster, and none meets it in both. Over the
MySQL protocol the median ratios lie between 0.98 and 1.04 in both runs, Q1
included.

At 16 concurrent clients on the mixed workload the servers of 0.1.8 completed
234 to 309 queries per second and those of 0.1.9 247 to 313, without errors.
All answers were equal between the servers before the rounds began. Time taken
by other guests was 0.03% and 0.09% over all rounds and at most 4.8% in any
single block of samples. The second run was less even than the first:
ClickHouse's Q4, run once a round as a control, took 70 to 88 ms in the first
and 71 to 94 ms in the second.

The raw samples are in
[the first run](q05-join-qualification/rel-0.1.9-alternating-a.jsonl) and
[the second](q05-join-qualification/rel-0.1.9-alternating-b.jsonl).

#### `COUNT(*)` over HTTP

The benchmark's Q1 is `SELECT COUNT(*) AS cnt`. It takes about half a
millisecond over HTTP, nearly all of it spent on the request and not on the
count. **In both releases its speed depends on how the statement is spelled**,
and the harness's spelling is one of the fast ones in 0.1.8 and not in 0.1.9.
Ten spellings over the 20M table on the same four servers, eight rounds, in
queries per second at 16 clients:

| Statement | v0.1.8 | 0.1.9 | Ratio |
|---|---:|---:|---:|
| `COUNT(*) AS cntx` | 7,788 | 6,371 | 0.82 |
| `COUNT(*) AS cnt` | 7,403 | 6,294 | 0.85 |
| `COUNT(*) cnt` | 7,446 | 6,359 | 0.85 |
| `count(*)` | 6,256 | 6,297 | 1.01 |
| `COUNT(*) AS total` | 6,168 | 6,252 | 1.01 |
| `COUNT(*) AS c` | 6,222 | 6,308 | 1.01 |
| `COUNT(*) AS n` | 6,200 | 6,306 | 1.02 |
| `COUNT(*) AS order_count` | 6,200 | 6,302 | 1.02 |
| `COUNT(*) AS rows_in_all` | 6,304 | 7,259 | 1.15 |
| `COUNT(*)` | 6,431 | 7,808 | 1.21 |
| **Mean of the ten** | **6,642** | **6,555** | **0.99** |
| `SELECT 1`, for comparison | 6,405 | 6,363 | 0.99 |

Three spellings are slower in 0.1.9 by 15% to 18%, two are faster by 15% and
21%, and five differ by at most 2%. Averaged over the ten, 0.1.9 completes 1.3%
fewer. So the loss on Q1 is real for that text and does not hold for the
statement as such. Why the spelling matters is not known. The samples are in
the [spelling report](q05-join-qualification/rel-0.1.9-count-spellings.json).

#### Planning time of ordered statements

0.1.9 binds `ORDER BY` anew. The time of an `EXPLAIN` over the MySQL protocol
shows what that costs: 10,000 runs a server and pass, every text different so
that no kept plan answers, on the profile-guided binaries, two servers per
release, two passes. Medians in microseconds, both servers:

| Statement | First pass v0.1.8 | First pass 0.1.9 | Second pass v0.1.8 | Second pass 0.1.9 |
|---|---:|---:|---:|---:|
| `SELECT COUNT(*)` | 52.9 / 52.0 | 56.0 / 52.5 | 46.1 / 46.7 | 49.0 / 49.7 |
| `SELECT COUNT(*)`, executed | 85.1 / 86.0 | 87.7 / 86.5 | 80.1 / 85.6 | 84.2 / 84.6 |
| no `ORDER BY` | 54.3 / 58.4 | 59.6 / 58.2 | 51.3 / 51.8 | 52.8 / 49.5 |
| `ORDER BY` alias | 60.5 / 62.7 | 63.8 / 62.5 | 55.7 / 56.4 | 55.7 / 55.3 |
| `ORDER BY` qualified name | 64.0 / 65.4 | 65.4 / 66.5 | 59.5 / 56.8 | 59.5 / 56.9 |
| `ORDER BY` position | 60.7 / 63.6 | 62.7 / 64.2 | 56.4 / 55.0 | 55.6 / 53.5 |
| grouped join, no `ORDER BY` | 81.3 / 83.8 | 86.8 / 86.7 | 78.4 / 80.3 | 80.5 / 77.1 |
| grouped join, `ORDER BY` alias | 86.7 / 91.0 | 93.9 / 94.1 | 87.9 / 86.6 | 90.2 / 85.1 |
| grouped join, `ORDER BY` qualified name | 87.3 / 88.3 | 93.6 / 93.7 | 85.0 / 85.0 | 85.9 / 88.3 |
| grouped join, `ORDER BY` position | 85.2 / 88.9 | 89.7 / 94.5 | 85.4 / 82.7 | 84.6 / 85.4 |
| `GROUP BY YEAR(d)`, no `ORDER BY` | 62.0 / 65.5 | 65.2 / 65.1 | 59.2 / 58.8 | 59.2 / 60.4 |
| `GROUP BY YEAR(d) ORDER BY YEAR(d)` | 69.0 / 70.8 | 71.6 / 72.9 | 66.8 / 64.5 | 64.5 / 70.0 |
| six keys, no `ORDER BY` | 81.4 / 85.1 | 86.2 / 88.0 | 79.8 / 82.9 | 77.6 / 82.4 |
| six keys, eight `ORDER BY` terms | 103.3 / 103.0 | 113.7 / 114.5 | 102.1 / 108.9 | 106.8 / 109.2 |

The six keys with eight `ORDER BY` terms took 11 µs more in the first pass and
2.5 µs in the second, where the servers of one release differ by up to 7 µs.
The grouped join ordered by a qualified name is the only statement on which
both servers of 0.1.9 are slower than both of 0.1.8 in both passes, by 6 and 2
µs. `EXPLAIN SELECT COUNT(*)` is 2 and 3 µs slower on average, and clear of
the servers' own difference in the second pass only. Next to queries that take
milliseconds none of this is measurable. The blocks and the full texts are in
the [planning report](q05-join-qualification/rel-0.1.9-planning.json).

#### The two harness pairs

`bun run benchmark/run.ts` ran four times: baseline, candidate, then candidate,
baseline. Medians of the memo-disabled engine track in ms, fifteen samples
after two warmups:

| Query | First pair v0.1.8 | First pair 0.1.9 | Change | Reversed pair v0.1.8 | Reversed pair 0.1.9 | Change |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.55 | 0.80 | +45.5% | 0.62 | 0.66 | +6.5% |
| Q2: Filtered count | 2.38 | 2.84 | +19.3% | 2.38 | 2.26 | −5.0% |
| Q3: Group by status | 8.92 | 9.12 | +2.2% | 8.25 | 9.29 | +12.6% |
| Q4: Region × status breakdown | 10.73 | 11.12 | +3.6% | 11.08 | 14.66 | +32.3% |
| Q5: Monthly revenue (2023) | 7.86 | 8.78 | +11.7% | 8.96 | 9.26 | +3.4% |
| Q6: Top 10 spenders | 19.16 | 15.97 | −16.6% | 19.66 | 19.61 | −0.2% |
| Q7: Regional analytics | 29.80 | 28.03 | −5.9% | 26.44 | 29.90 | +13.1% |
| Q8: Join users + orders | 17.03 | 14.93 | −12.3% | 13.46 | 14.59 | +8.4% |

Q1, Q3, Q4 and Q5 read slower in 0.1.9 in both pairs. In one of the two pairs
each of them does so by only 2% to 7%, which is less than two runs of one
release differ on that query (Q4: 32% between the two runs of 0.1.9), and in
the alternating rounds Q3, Q4 and Q5 are within 3% of 0.1.8. These pairs
therefore show no change on those three, and they could not have shown a small
one. Q1 on its own at 1 to 16 concurrent clients completed 9% to 26% fewer
queries per second in 0.1.9, with the spelling discussed above. The memo track,
where every median is at most 1.5 ms, swings by as much in either direction.

The fact table was not merged here: it had 195 to 199 segments in all four
runs. Every canonical and novel query matched MySQL, the harness gate passed,
and both engines reported zero concurrency errors at every client count. The
harness PASS covers exact answers and its memo-dashboard speed threshold; it
is not a cross-revision regression gate.

MySQL's reference was measured once on this host before, by a separate run of
the baseline harness, **while builds and loading ran beside it**. Its answers
are what counts; MySQL's times in these four reports, and the speedups over
MySQL computed from them, are not a fair measurement and are not used. The four
checkouts differed from their commits in that one file only, under the
dirty-tree override.

The raw reports are the
[first baseline](q05-join-qualification/rel-0.1.9-eight-query-baseline.json),
[first candidate](q05-join-qualification/rel-0.1.9-eight-query-candidate.json),
[second candidate](q05-join-qualification/rel-0.1.9-eight-query-candidate-repeat.json)
and
[second baseline](q05-join-qualification/rel-0.1.9-eight-query-baseline-repeat.json)
runs.

### Release gate

The release's validation run is separate; it was not repeated here. On the
candidate commit its oracle stage matched all 4,504 fixed-corpus queries
against MySQL 8.4.11, and its E2E stages record 8,480 checks passed with 0
failed, 3 documented-gap warnings and 49 skipped against both MySQL 8.4 and
8.0.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Everything ran on one 16-vCPU, 31 GiB AMD EPYC cloud host with a local
  docker daemon. The 20M benchmark still limits each engine container to eight
  CPUs and 8 GiB.
- The retained replica was built by a copy of the setup half of
  `benchmark/run-tpch.ts`, kept outside the repository, with the candidate
  tree's `seed.ts`, as for 0.1.8. The builds ran while the replica and the
  20M servers were prepared, and nothing was measured then except MySQL's
  reference. The baseline's native binary and the layers of its image are those
  built for the earlier candidate's study, checked by digest.
- Each arm had its own copy of the replica, and both ran every TPC-H
  measurement twice. In the 0.1.8 study the arms shared one copy and only the
  target was repeated.
- `benchmark/replay-tpch.ts` and the queries are the same in both trees; the
  replays ran the candidate tree's copy. `benchmark/run.ts` differs only in
  the progress it shows of the image build and of long MySQL queries, and the
  candidate's tree uses a newer MySQL driver (3.25.0 instead of 3.23.2). Each
  harness run used its own tree's copy and driver; the alternating rounds used
  one driver for all servers.
- The alternating rounds ran a second server of each release in place of the
  0.1.8 study's third server, which held merging off. They were driven by a
  script outside the repository, with the harness's queries and container
  limits.
- The ten spellings and the planning times are additions: the spellings because
  Q1 had stood out in the study of the earlier candidate, the planning times
  because the binding of `ORDER BY` changed after it.

## Historical: 0.1.8 release requalification (superseded)

This section records the requalification for the 0.1.8 release, before the
0.1.9 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.8 stable release. The baseline is the
previous stable release, tag `v0.1.7` (tag object
`b3a7784dc74ef21ce247f01a657e3cf48439db0b`, commit
`8ba6ac0808cc48e6377876ad12332ae6f12044fb`). The candidate is the 0.1.8
release tree (`2c8539d939ead1fa6fea29b85a0f225125243bc8`); the commits after
it bank evidence, docs and the version only. Both releases contain the Q05
join change this file first qualified, so this pair measures what every
engine change between the two releases did to it. It does not isolate any
single commit.

Both TPC-H executables are plain release builds (not profile-guided) from
clean detached checkouts, each with its own target directory and the same
prebuilt dashboard. Each was built with the compiler its own tree pins: rustc
1.97.0 for the baseline, 1.99.0 for the candidate. Their SHA-256 digests are
`0348d95a…` for the baseline and `08f19230…` for the candidate. The raw
reports record them in full.

### Configuration and host

**These numbers are not comparable with the 0.1.7 tables below.** The 0.1.7
study ran on an AMD Ryzen 9 9950X. This one ran on a 16-vCPU cloud host with
an AMD EPYC processor (31 GiB of RAM, `/dev/kvm` present), because no Ryzen
host was free, and it is clearly slower: the 0.1.7 release answers Q05 in
about 330 ms here and answered it in 125 ms there. Compare the two arms only
within each table. The Pintail server ran as a native process and the harness
MySQL 8.4 source in a container beside it, one workload after another.

Both arms used a 4 GiB query-memory ceiling. `innodb_buffer_pool_size` on the
harness MySQL was raised to 4 GiB before seeding, and every replay report
records it at that value. The matched comparison allows 16 GiB of spill per
query and 32 GiB in total. The one-second target uses the default spill
limits of 1 GiB and 8 GiB.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable, and a copy of it was put aside before any
candidate opened it. Each executable was then started on that replica in
turn, one at a time, the baseline first, and replayed with
`benchmark/replay-tpch.ts`. Each replay runs the query against MySQL again and
compares the ordered answers exactly. Loading and snapshot time are excluded.
The four-query comparison uses one warmup and three measured runs. The target
uses two warmups and fifteen measured runs.

Before every replay the harness waited for the server's background work to
end. The 0.1.7 study's rule, at most 0.05 s of CPU in each of three
consecutive 10-second windows, never holds for a 0.1.7 server on this host:
idle, with not one file changing, it uses 0.13 s or more in every window. The
rule used here, for both arms, is at most 0.5 s of CPU in each of three
consecutive windows and not one segment or manifest file added, changed or
removed during them. The baseline met it after 30 s and the candidate after
**130 s**, the time it took to rewrite the replica in its own segment format.
The candidate then used 0.02 to 0.04 s a window, so before its four-query
replay it met the older rule as well.

The host ran nothing else of this study's while measuring. In the whole-host
[load samples](q05-join-qualification/rel-0.1.8-host-load.json), taken every
15 seconds, the host's own management agents used 13% of one logical CPU on
average while the TPC-H part ran and never more than 44%.

### Measured TPC-H results (retained replica)

| Query | v0.1.7 median ms | 0.1.8 median ms | Speedup |
|---|---:|---:|---:|
| q01-pricing-summary | 5,589.35 | 114.40 | 48.86× |
| q03-shipping-priority | 157.96 | 105.30 | 1.50× |
| q05-local-supplier-volume | 329.92 | 316.05 | 1.04× |
| q10-returned-item-reporting | 422.27 | 363.52 | 1.16× |

Every sample in both arms matched MySQL exactly. The two arms also produced
identical answer and SQL hashes. No query is slower in the candidate.

Three runs do not settle the smaller differences on this host. The three
samples of Q05 lie between 310 and 368 ms in the baseline and between 258 and
319 ms in the candidate, and those of Q10 between 343 and 470 and between 345
and 410 ms: the ranges overlap, so this table shows neither query as changed.
Those of Q01 and Q03 do not overlap.

With the default spill limits, the candidate's fifteen Q05 samples have a
**291.91 ms median and a 455.31 ms p95**, and the slowest sample is 455.31
ms. Every sample is under one second, and every answer is exact (answer
SHA-256 `917d70a3…`, the same as the original study's). The same
fifteen-sample target was repeated once on the same replica:
**303.66 ms median, 321.24 ms p95**, also all exact. Both runs are banked;
the first is the target of record.

Because three samples left Q05 open, the baseline ran the same fifteen-sample
target once, on the copy of the replica that no candidate had opened:
335.61 ms median, 445.74 ms p95, all exact. The candidate's two medians are
13% and 10% below it. The single slow samples are of the same size in both
arms.

The `EXPLAIN ANALYZE` profiles keep the join shape of 0.1.7:

| Q05 profile observation | v0.1.7 | 0.1.8 |
|---|---:|---:|
| Fact segments read | 31 | 31 |
| Fact rows emitted to the intermediate join | 857,148 | 170,678 |
| Fact storage blocks decoded | 1,564 of 3,124 | 1,564 of 3,124 |
| Fact scan time in the profile | 19.8 ms | 24.1 ms |
| Final joined rows | 6,869 | 6,869 |
| Output rows | 5 | 5 |
| Spill files | 0 | 0 |
| Total spill bytes written | 0 | 0 |

The candidate's fact scan drops the rows that match no supplier itself, so it
emits exactly the 170,678 rows the intermediate join keeps in both arms. Most
of the statement's time is in the outer join in both profiles (226 of 285 ms
and 203 of 260 ms), which receives the same rows either way; that is why Q05
gains little.

In Q01 the time went from the aggregate: 5,695 ms of its own in the
baseline's profile and 13 ms in the candidate's, over the same blocks and the
same 5,576,143 rows, with the candidate's scan taking 78 ms instead of 15.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.8-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.8-tpch-candidate.json),
[default-spill target](q05-join-qualification/rel-0.1.8-q05-target.json),
[repeated target](q05-join-qualification/rel-0.1.8-q05-target-repeat.json) and
[baseline target](q05-join-qualification/rel-0.1.8-q05-target-baseline.json)
replays, each with every sample; the four-query reports also hold the
profiles.

### Layout

The two arms read the same storage layout. After its start the candidate
rewrote every segment of the replica from format 7 to format 8, table by
table, but kept their number (31 for the fact table) and their size (the
segments of each of the six largest tables have the same total size to the
byte before and after). No supplement with merges
turned off was needed, unlike in 0.1.7. The baseline was not started on the
rewritten replica: a 0.1.7 server cannot read it, as the upgrade notes say.

### 20M comparison

All 20M figures come from a second 16-vCPU AMD EPYC host of the same kind as
the TPC-H host (host fingerprint `be066b00…`), and the [storage scan
qualification](storage-scan-qualification.md) uses the same runs. Each engine
container was limited to eight CPUs and 8 GiB, and Pintail's query-memory
ceiling was 4 GiB. The two images are what each tree's own Dockerfile builds
by default, as each release ships: a plain release build for the baseline, a
profile-guided one for the candidate, both compiled with rustc 1.97.1. The
differences below therefore include the build mode; the TPC-H part above
compares plain builds.

Two pairs of harness runs came first and **contradict each other**. The
comparison therefore rests on a third measurement, which alternates the two
releases on merged tables. All three are shown as measured.

#### The two harness pairs

`bun run benchmark/run.ts` ran four times: candidate, baseline, then in the
opposite order baseline, candidate. Medians of the memo-disabled engine track
in ms, fifteen samples after two warmups:

| Query | First pair v0.1.7 | First pair 0.1.8 | Change | Reversed pair v0.1.7 | Reversed pair 0.1.8 | Change |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.74 | 0.86 | **+16.2%** | 1.02 | 0.47 | −53.9% |
| Q2: Filtered count | 4.28 | 3.36 | −21.5% | 4.09 | 2.01 | −50.9% |
| Q3: Group by status | 11.44 | 13.20 | **+15.4%** | 11.22 | 8.96 | −20.1% |
| Q4: Region × status breakdown | 15.41 | 35.48 | **+130.2%** | 15.10 | 13.04 | −13.6% |
| Q5: Monthly revenue (2023) | 12.24 | 16.48 | **+34.6%** | 12.26 | 9.45 | −22.9% |
| Q6: Top 10 spenders | 20.97 | 37.70 | **+79.8%** | 26.04 | 18.17 | −30.2% |
| Q7: Regional analytics | 37.06 | 58.97 | **+59.1%** | 37.98 | 29.88 | −21.3% |
| Q8: Join users + orders | 20.14 | 19.28 | −4.3% | 19.83 | 16.78 | −15.4% |

In the first pair the candidate is slower on six of the eight queries; in the
reversed pair it is faster on all eight. **The cause of the slow first
candidate run is not known.** What was observed:

- ClickHouse, the same image in every run, was 15% to 73% slower in the first
  candidate run than in the baseline run after it. That speaks for a slower
  host during that run. It does not account for all of Pintail's difference:
  on Q4 and Q6 Pintail lost more than ClickHouse did.
- That host's
  [load samples](q05-join-qualification/rel-0.1.8-host-load-20m.json) show no
  foreign process above 0.6 of a logical CPU while those queries ran. Time taken by other guests of the physical machine
  was not recorded.
- The fact table's layout differed between all four runs. In both baseline
  runs it was still being merged, at 184 to 190 segments. The first candidate
  run had waited through MySQL's slow reference queries, and its table was
  merged to 107; in the second it still had 196 or 197.

In all four runs every canonical and novel query matched MySQL, the harness
gate passed, and both engines reported zero concurrency errors at every client
count. The harness PASS covers exact answers and its memo-dashboard speed
threshold; it is not a cross-revision regression gate. MySQL's reference
times and answers were measured by the first candidate run and reused by the
other three, whose checkouts differed from their commits in that one file
only, under the dirty-tree override. The first candidate run is also the
release validation's own benchmark run and stays its evidence, so the
release's banked benchmark shows the slower figures.

The raw reports are the
[first candidate](q05-join-qualification/rel-0.1.8-eight-query-candidate.json),
[first baseline](q05-join-qualification/rel-0.1.8-eight-query-baseline.json),
[second baseline](q05-join-qualification/rel-0.1.8-eight-query-baseline-repeat.json)
and
[second candidate](q05-join-qualification/rel-0.1.8-eight-query-candidate-repeat.json)
runs.

#### Alternating rounds on merged tables

Both releases then ran side by side on the same host, each in its own
container with a replica it had copied itself from the same MySQL source.
Measuring began once no segment count had changed for a minute and less than
0.6 of a logical CPU was busy: the baseline's fact table had come to rest at
**74 segments** and the candidate's at **107**. The servers were then
restarted with settled-result memoization disabled. In each of 16 rounds every query ran on one release and
then on the other, two warmups and fifteen samples over HTTP and the same over
the MySQL protocol, and the order of the releases swapped every round. The
rule was fixed before any figure was read: a query counts as slower when the
median of its per-round ratios is above 1.10 and the candidate is slower in at
least three quarters of the rounds.

| Query (HTTP) | v0.1.7 median ms | 0.1.8 median ms | v0.1.7 min ms | 0.1.8 min ms | Median of round ratios | Range of round ratios | Rounds slower |
|---|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.42 | 0.41 | 0.30 | 0.29 | 0.99 | 0.71–1.25 | 7 of 16 |
| Q2: Filtered count | 3.57 | 2.06 | 3.09 | 1.69 | 0.58 | 0.53–0.61 | 0 of 16 |
| Q3: Group by status | 10.10 | 8.16 | 9.20 | 7.24 | 0.80 | 0.76–1.09 | 1 of 16 |
| Q4: Region × status breakdown | 14.06 | 11.55 | 12.85 | 10.37 | 0.82 | 0.76–0.91 | 0 of 16 |
| Q5: Monthly revenue (2023) | 13.60 | 11.05 | 12.37 | 10.16 | 0.81 | 0.79–1.11 | 1 of 16 |
| Q6: Top 10 spenders | 19.62 | 16.21 | 16.93 | 14.13 | 0.82 | 0.65–0.88 | 0 of 16 |
| Q7: Regional analytics | 36.31 | 32.69 | 32.56 | 30.88 | 0.89 | 0.76–0.98 | 0 of 16 |
| Q8: Join users + orders | 18.10 | 15.06 | 14.80 | 12.27 | 0.83 | 0.69–0.91 | 0 of 16 |

**No query is slower in the candidate.** Q1 is unchanged and the other seven
are 11% to 42% faster. The MySQL protocol gives the same picture, with median
ratios from 0.51 to 0.99. At 16 concurrent clients on the mixed workload the
baseline completed 293, 305 and 316 queries per second in three runs and the
candidate 300, 341 and 336, without errors. All answers were equal between the
releases before the rounds began; this run did not compare them with MySQL
again. Time taken by other guests was at most 0.5% in any block of samples,
and ClickHouse's Q4, run once a round as a control, stayed between 64 and 75
ms.

So 107 merged segments do not by themselves make 0.1.8 slower than 0.1.7, and
the first pair's figures were not reproduced. That does not explain them.

A third server in the same rounds ran the candidate with merging held off, on
the 200 segments it had copied. It answered Q5 in 7.30 ms and Q7 in 26.27 ms,
against 11.05 and 32.69 ms on the merged table; the other six queries differ
by less than 0.9 ms. On its merged table 0.1.8 therefore needs about half as
much time again for Q5 and a quarter more for Q7 than on the unmerged one; the
repeated rounds below show the same (8.33 and 27.77 ms unmerged). The baseline
was not measured unmerged.

The 16 rounds were repeated on the same three servers 38 minutes after the
first run had ended. No segment count had changed (74, 107 and 200). The host
was slower and less even this time, with up to 1.7% of its time taken by other
guests in a block of samples:

| Query (HTTP) | v0.1.7 median ms | 0.1.8 median ms | Median of round ratios | Range of round ratios | Rounds slower | Ratio over the MySQL protocol |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.63 | 0.59 | 0.93 | 0.77–1.36 | 7 of 16 | 0.97 |
| Q2: Filtered count | 3.92 | 2.37 | 0.60 | 0.53–0.70 | 0 of 16 | 0.56 |
| Q3: Group by status | 11.77 | 9.57 | 0.83 | 0.75–0.88 | 0 of 16 | 0.82 |
| Q4: Region × status breakdown | 15.40 | 13.00 | 0.85 | 0.77–1.13 | 1 of 16 | 0.84 |
| Q5: Monthly revenue (2023) | 15.31 | 12.56 | 0.82 | 0.74–0.99 | 0 of 16 | 0.81 |
| Q6: Top 10 spenders | 25.01 | 21.36 | 0.92 | 0.59–1.03 | 1 of 16 | 0.80 |
| Q7: Regional analytics | 44.01 | 36.62 | 0.81 | 0.65–1.00 | 0 of 16 | 0.80 |
| Q8: Join users + orders | 21.45 | 19.00 | 0.88 | 0.70–1.03 | 1 of 16 | 0.86 |

Again no query is slower in the candidate. At 16 clients the baseline
completed 266, 273 and 261 queries per second and the candidate 263, 291 and
279. Between the two runs the servers were not restarted and received only the
row counts that read the segment number, and one Q1 of a start that was broken
off. The servers' disk reads were counted this time, and none were recorded in
any block. These rounds therefore say nothing about merged tables that have to
be read from the disk.

The raw samples are in
[the first alternating run](q05-join-qualification/rel-0.1.8-alternating-a.jsonl)
and
[the one after the idle time](q05-join-qualification/rel-0.1.8-alternating-b.jsonl).

A harness pair was also started on the TPC-H host and abandoned unfinished,
because MySQL's cold Q6 alone took 2,779 s (46 minutes) on that host's disk.
Nothing of it is used here.

### Release gate

The release's validation run is separate; it was not repeated here. On the
candidate commit its oracle stage matched all 4,500 fixed-corpus queries
against MySQL 8.4.13, and its E2E stages record 8,479 checks passed with 0
failed, 4 documented-gap warnings and 49 skipped against both MySQL 8.4 and
8.0.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Everything ran on 16-vCPU, 31 GiB cloud hosts with a local docker daemon,
  AMD EPYC instead of the Ryzen 9 9950X of 0.1.7. The 20M benchmark still
  limits each engine container to eight CPUs and 8 GiB.
- The retained replica was built by a copy of the setup half of
  `benchmark/run-tpch.ts`, kept outside the repository, that raised the MySQL
  buffer pool before seeding. It uses the same schema, seed-42 generator and
  snapshot path, with the candidate tree's `seed.ts`, which loads the same
  rows over several connections. The benchmark images were being built while
  the replica was created, and nothing was measured then. The session files
  were kept outside the repository.
- The wait for background work uses the rule described under *Configuration
  and host*, not the one of 0.1.7.
- The baseline also ran the fifteen-sample target, on a copy of the replica;
  0.1.7 ran it on the candidate only.
- `benchmark/replay-tpch.ts` is the same in both trees; the TPC-H replays ran
  the candidate tree's copy. `benchmark/run.ts` differs: the candidate's
  rounds its summary figures to 0.1 ms instead of whole milliseconds and
  carries an optional cache study, which was off. Each arm of the 20M pairs ran
  its own tree's copy; the tables here are computed from the raw samples, which
  both record in the same way.
- The 20M part ran on a second host of the same kind. Its comparison rests on
  alternating rounds driven by a script outside the repository, with the
  harness's queries and container limits, because the two harness pairs
  disagreed. Three of the four harness runs used the dirty-tree override for
  the shared MySQL reference file.

## Historical: 0.1.7 release requalification (superseded)

This section records the requalification for the 0.1.7 release, before the
0.1.8 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.7 stable release. The baseline is the
previous stable release, tag `v0.1.6` (tag object
`2e0939feec665b49ad3bdf0714916a1b0e63adb1`, commit
`596a934c5bfef63de4acad1e46806e152e79ecca`). The candidate is the 0.1.7
release tree (`938dd95a1d0f8f7ae56775e098fea8950c372f97`), whose engine
crates and benchmark harness are identical to every commit since `3d52881f`;
the commits after it bank evidence and docs only. Both releases contain the
Q05 join change this file first qualified, so this pair measures what every
engine change between the two releases did to it, including the version 7
segment format, the shared block cache, the vector decoding kernels and
aggregation on the decoding workers. It does not isolate any single commit.

Both executables are release builds from clean detached checkouts, each with
its own target directory and the dashboard prebuilt, built with rustc 1.97.1.
Their SHA-256 digests are `45ca6a61…` for the baseline and `1593e802…` for
the candidate. The raw reports record them in full.

### Configuration and host

**These numbers are not comparable with the 0.1.6 tables below.** The 0.1.6
study ran on 8-vCPU cloud hosts. This one ran every workload on one 16-vCPU
cloud host (AMD Ryzen 9 9950X, 31 GiB of RAM, `/dev/kvm` present, so not a
fallback VM) with a local docker daemon, one workload after another: the
Pintail server as a native process and the harness MySQL 8.4 source in a
container beside it. Compare the two arms only within each table.

Both arms used a 4 GiB query-memory ceiling. `innodb_buffer_pool_size` on the
harness MySQL was raised to 4 GiB before seeding, and every replay report
records it at that value. The matched comparison allows 16 GiB of spill per
query and 32 GiB in total. The one-second target uses the default spill
limits of 1 GiB and 8 GiB.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable and kept. Each executable was then started on
that replica in turn, one at a time, the baseline first, and replayed with
`benchmark/replay-tpch.ts`. Each replay runs the query against MySQL again and
compares the ordered answers exactly. Loading and snapshot time are excluded.
Before every replay the harness waited until the server process had used no
more than 0.05 s of CPU in each of three consecutive 10-second windows, so
background merges had finished: 30 s for the baseline, **140 s for the
candidate**, whose merges rewrote the retained replica's fact table from 61
segments into 31 (see *Layout* below). The four-query comparison uses one
warmup and three measured runs. The target uses two warmups and fifteen
measured runs.

The host ran nothing else of this study's while measuring. The host's own
management agents did run: in the whole-host
[load samples](q05-join-qualification/rel-0.1.7-host-load.json), taken every
15 seconds, they appear in brief bursts. Around the TPC-H replays two bursts
of about one logical CPU were sampled, both while a candidate server waited
for its merges and none during a measured replay. During the 20M pair they
reached about three logical CPUs while the first run built its image and
seeded MySQL, and one burst of 0.7 of a CPU was sampled during the first
candidate run.

### Measured TPC-H results (retained replica)

| Query | v0.1.6 median ms | 0.1.7 median ms | Speedup |
|---|---:|---:|---:|
| q01-pricing-summary | 2,985.90 | 2,838.67 | 1.05× |
| q03-shipping-priority | 134.12 | 55.06 | 2.44× |
| q05-local-supplier-volume | 244.69 | 125.21 | 1.95× |
| q10-returned-item-reporting | 259.54 | 152.89 | 1.70× |

Every sample in both arms matched MySQL exactly. The two arms also produced
identical answer and SQL hashes. No query is slower in the candidate. A
repeat of the candidate's four-query replay after the 20M pair, on the same
replica, measured 2,778.72, 57.28, 123.69 and 149.21 ms
([report](q05-join-qualification/rel-0.1.7-tpch-candidate-repeat.json)).

With the default spill limits, the candidate's fifteen Q05 samples have a
**122.70 ms median and a 134.64 ms p95**, and the slowest sample is 134.64
ms. Every sample is under one second, and every answer is exact (answer
SHA-256 `917d70a3…`, the same as the original study's). The same
fifteen-sample target was repeated once on the same replica, as 0.1.6 did:
**120.76 ms median, 151.16 ms p95**, also all exact. Both runs are banked;
the first is the target of record.

The `EXPLAIN ANALYZE` profiles keep the join shape of 0.1.6:

| Q05 profile observation | v0.1.6 | 0.1.7 |
|---|---:|---:|
| Fact segments read | 61 | 31 |
| Fact rows emitted to the intermediate join | 857,315 | 857,148 |
| Fact storage blocks decoded | 2,526 of 2,526 | 1,564 of 3,124 |
| Fact scan time in the profile | 30.9 ms | 8.6 ms |
| Final joined rows | 6,869 | 6,869 |
| Output rows | 5 | 5 |
| Spill files | 0 | 0 |
| Total spill bytes written | 0 | 0 |

The candidate's fact scan emits 167 fewer rows to the join and skips half the
blocks of the merged segments; the final join and the answer are the same.
The block counts are not comparable across the two versions: on an unmerged
copy of the same layout (below), the candidate reports 1,684 of 1,684 blocks
for the same 61 segments the baseline reports as 2,526 of 2,526. This study
did not establish what the two counters count differently.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.7-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.7-tpch-candidate.json),
[default-spill target](q05-join-qualification/rel-0.1.7-q05-target.json) and
[repeated target](q05-join-qualification/rel-0.1.7-q05-target-repeat.json)
replays, each with every sample and its profile.

### Layout

The retained-replica pair is not like for like in storage layout. The
candidate's background merges rewrote the replica the baseline had built
(61 fact segments into 31, written in segment format 7) before its replays.
That is what an upgraded data directory does once its merges settle, but it
also means the baseline can no longer read the replica: a baseline replay
attempted after the candidate's runs failed with `unsupported format version`
on the fact table, as the 0.1.7 upgrade notes say a pre-0.1.7 binary must.

To separate execution from layout, a second SF1 replica was built with the
baseline executable from a fresh MySQL source (same generator and seed) and
copied three times before any candidate touched it. Each copy was used by one
server process, with the matched spill limits:

| Query | v0.1.6 | 0.1.7, merges off | 0.1.7, merges on |
|---|---:|---:|---:|
| Fact segments read by Q05 | 61 | 61 | 31 |
| q01-pricing-summary | 3,029.00 | 2,792.74 | 2,802.66 |
| q03-shipping-priority | 134.98 | 50.61 | 54.09 |
| q05-local-supplier-volume | 246.90 | 106.85 | 108.60 |
| q10-returned-item-reporting | 266.99 | 141.23 | 146.57 |

Medians in ms over three measured runs; every answer exact. "Merges off" is
`PINTAIL_COMPACTION_INPUT_ROWS=1`, which keeps the candidate from merging;
the candidate then read the baseline's 61 segments unchanged. The speedup
holds without the merge, so it comes from execution, not from the rewritten
layout. The reports are the
[baseline](q05-join-qualification/rel-0.1.7-second-replica-baseline.json),
[merges-off candidate](q05-join-qualification/rel-0.1.7-second-replica-candidate-no-merge.json)
and [merges-on candidate](q05-join-qualification/rel-0.1.7-second-replica-candidate.json)
replays.

### 20M paired comparison

`bun run benchmark/run.ts` ran four times on the same host, alternating
clean checkouts: baseline, candidate, baseline, candidate (host fingerprint
`5f2a571f…`). Each checkout was reset to its commit before each run and left
untouched during it. Each engine container was limited to eight CPUs and
8 GiB, and Pintail's query-memory ceiling was 4 GiB. Neither tree's banked
MySQL reference matched this host, so every run measured its own. In every
run, all eight canonical queries and all novel-query families matched MySQL,
the harness gate passed, and both engines reported zero concurrency errors at
every client count. The idle MySQL source of the TPC-H replica stayed up,
unqueried, during these runs.

The table uses the memo-disabled engine track of the first pair, with
fifteen measured samples after two warmups:

| Query | v0.1.6 median ms | 0.1.7 median ms | v0.1.6 min ms | 0.1.7 min ms | Median change |
|---|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.63 | 0.38 | 1.46 | 0.30 | −76.7% |
| Q2: Filtered count | 27.14 | 2.82 | 26.07 | 2.66 | −89.6% |
| Q3: Group by status | 90.69 | 12.68 | 87.15 | 11.38 | −86.0% |
| Q4: Region × status breakdown | 103.37 | 14.97 | 101.04 | 13.98 | −85.5% |
| Q5: Monthly revenue (2023) | 53.15 | 13.22 | 51.59 | 12.74 | −75.1% |
| Q6: Top 10 spenders | 277.60 | 23.03 | 266.80 | 21.03 | −91.7% |
| Q7: Regional analytics | 228.37 | 35.18 | 222.96 | 31.67 | −84.6% |
| Q8: Join users + orders | 174.11 | 17.10 | 165.01 | 15.98 | −90.2% |

Pooling the two runs of each arm, thirty samples each:

| Query | v0.1.6 run medians ms | 0.1.7 run medians ms | v0.1.6 pooled median | 0.1.7 pooled median | v0.1.6 pooled min | 0.1.7 pooled min | Pooled median change | Pooled min change |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.63 / 1.82 | 0.38 / 0.36 | 1.74 | 0.38 | 1.46 | 0.26 | −78.4% | −82.2% |
| Q2: Filtered count | 27.14 / 27.77 | 2.82 / 2.97 | 27.48 | 2.91 | 25.36 | 2.66 | −89.4% | −89.5% |
| Q3: Group by status | 90.69 / 86.50 | 12.68 / 11.92 | 89.10 | 12.41 | 84.74 | 10.64 | −86.1% | −87.4% |
| Q4: Region × status breakdown | 103.37 / 112.63 | 14.97 / 16.96 | 105.53 | 16.03 | 101.04 | 13.98 | −84.8% | −86.2% |
| Q5: Monthly revenue (2023) | 53.15 / 55.46 | 13.22 / 14.94 | 54.17 | 13.62 | 51.59 | 12.74 | −74.9% | −75.3% |
| Q6: Top 10 spenders | 277.60 / 290.39 | 23.03 / 30.85 | 282.72 | 24.31 | 266.80 | 21.03 | −91.4% | −92.1% |
| Q7: Regional analytics | 228.37 / 229.18 | 35.18 / 40.24 | 228.97 | 38.35 | 221.03 | 31.67 | −83.3% | −85.7% |
| Q8: Join users + orders | 174.11 / 182.63 | 17.10 / 17.70 | 179.32 | 17.32 | 164.90 | 15.39 | −90.3% | −90.7% |

**No query is slower in the candidate.** Every candidate run is faster than
every baseline run on every query, by far more than the run-to-run spread
(up to 12% between the two baseline runs and 34% between the two candidate
runs, on Q1 and Q6 respectively). The 0.1.6 study's regressions in Q8 and Q1
are gone on this host: Q8's pooled median fell from 179.32 to 17.32 ms. On
the memo track, every candidate pooled median is lower (−52% to −82%). At
16 concurrent clients on the mixed workload, Pintail completed 30.8 and 29.8
queries per second in the baseline runs and 251.0 and 254.6 in the candidate
runs. None of this is attributed to a particular commit.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.7-eight-query-baseline.json),
[candidate](q05-join-qualification/rel-0.1.7-eight-query-candidate.json),
[baseline repeat](q05-join-qualification/rel-0.1.7-eight-query-baseline-repeat.json)
and [candidate repeat](q05-join-qualification/rel-0.1.7-eight-query-candidate-repeat.json)
runs. The harness PASS covers exact answers and its memo-dashboard speed
threshold. It is not a cross-revision regression gate.

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. Its oracle run at `d9c6210c` passed all 2,586 cases byte-exact against
MySQL 8.4.11, and its banked E2E ledgers record 7,061 checks passed with 0
failed, 6 documented-gap warnings and 49 skipped against both MySQL 8.4 and
8.0. The commits between `d9c6210c` and the candidate only bank evidence and
docs; the engine crates and the benchmark harness are identical.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Everything ran on one 16-vCPU, 31 GiB cloud host with a local docker
  daemon, one workload after another, instead of the 8-vCPU hosts of 0.1.6.
  The 20M benchmark still limits each engine container to eight CPUs and
  8 GiB.
- The retained replica was built with a copy of `benchmark/run-tpch.ts`, kept
  outside the repository, that skipped the query suite and teardown, set the
  MySQL buffer pool itself before seeding and let the server settle for 60 s
  before stopping it. It uses the same schema, seed-42 generator and snapshot
  path. The session files were kept outside the repository.
- Each replay waited for the server's background work to finish first (see
  *Configuration and host*); 0.1.6 did not record such a wait.
- The candidate's merges rewrote the retained replica, so a second replica
  and a merges-off candidate arm were added (see *Layout*), and the
  candidate's four-query replay was repeated once after the 20M pair.
- `benchmark/replay-tpch.ts`, `benchmark/run-tpch.ts` and `benchmark/run.ts`
  are the same in both trees; each arm of the 20M pair ran its own tree's
  copy, and the TPC-H replays ran the candidate tree's copy.
- The 20M pair ran as two alternating clean pairs; no run used the dirty-tree
  override.

## Historical: 0.1.6 release requalification (superseded)

This section records the requalification for the 0.1.6 release, before the
0.1.7 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.6 stable release. The baseline is the
previous stable release, tag `v0.1.5` (tag object
`c8077a0dd15211ceb93b6c0a9b365d581665af1e`, commit
`2d328f8e2ed5681c0189607cbea424867faa869b`). The candidate is the 0.1.6
release tree (`8b343370ca9741b94d04012c88ffdd6dd330e24e`). Both releases
contain the Q05 join change this file first qualified, so this pair measures
what every engine change between the two releases did to it, including the
side index that 0.1.6 turns on by default. It does not isolate any single
commit.

Both executables are release builds from clean detached checkouts, with the
dashboard prebuilt. Their SHA-256 digests are `91df6f4e…` for the baseline and
`aa1a14d3…` for the candidate. The raw reports record them in full.

### Configuration and host

**These numbers are not comparable with the 0.1.5 tables below.** The 0.1.5
study ran Pintail on a 32-logical-CPU build host against MySQL on a separate
docker host. This one ran everything on one 8-vCPU cloud host (AMD Ryzen 9
9950X, 15 GiB of RAM) with a local docker daemon: the Pintail server as a
native process and the harness MySQL 8.4 source in a container beside it.
Compare the two arms only within each table.

Both arms used a 4 GiB query-memory ceiling. `innodb_buffer_pool_size` on the
harness MySQL was raised to 4 GiB before seeding, and every replay report
records it at that value. The matched comparison allows 16 GiB of spill per
query and 32 GiB in total. The one-second target uses the default spill
limits of 1 GiB and 8 GiB.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable and kept. Each executable was then started on
that replica in turn, one at a time, the baseline first, and replayed with
`benchmark/replay-tpch.ts`. Each replay runs the query against MySQL again and
compares the ordered answers exactly. Loading and snapshot time are excluded.
The four-query comparison uses one warmup and three measured runs. The target
uses two warmups and fifteen measured runs.

The host ran nothing else of this study's while measuring; the 20M pair and
the storage probes ran on two other hosts of the same type. The host's own
management agents did run: in the whole-host
[load samples](q05-join-qualification/rel-0.1.6-host-load.json), taken every
15 seconds, they appear in brief bursts of up to about one logical CPU on
this host. One such burst was sampled during the candidate's four-query
replay, and another during the default-spill target run, next to its two
slowest samples; see below.

### Measured TPC-H results (retained replica)

| Query | v0.1.5 median ms | 0.1.6 median ms | Speedup |
|---|---:|---:|---:|
| q01-pricing-summary | 3,158.05 | 3,205.61 | 0.99× |
| q03-shipping-priority | 311.75 | 155.70 | 2.00× |
| q05-local-supplier-volume | 396.29 | 267.82 | 1.48× |
| q10-returned-item-reporting | 414.42 | 292.50 | 1.42× |

Every sample in both arms matched MySQL exactly. The two arms also produced
identical answer and SQL hashes. q01 is 1.5% slower on the median, within
three-sample noise; the fresh-replica passes in the storage-scan
qualification measured it 2% faster.

With the default spill limits, the candidate's fifteen Q05 samples have a
**289.35 ms median and a 642.54 ms p95**, and the slowest sample is 642.54
ms. Every sample is under one second, and every answer is exact (answer
SHA-256 `917d70a3…`, the same as the original study's). Two samples, 483 ms
and 643 ms, sit well above the other thirteen (248–343 ms); a management-agent
burst was sampled at the same moment. The same fifteen-sample target was then
repeated once on the same replica: **233.63 ms median, 275.87 ms p95**, also
all exact. Both runs are banked; the first is the target of record.

The `EXPLAIN ANALYZE` profiles keep the join shape of 0.1.5:

| Q05 profile observation | v0.1.5 | 0.1.6 |
|---|---:|---:|
| Fact rows emitted to the intermediate join | 857,315 | 857,315 |
| Fact storage blocks decoded | 1,684 | 2,132 |
| Final joined rows | 6,869 | 6,869 |
| Output rows | 5 | 5 |
| Spill files | 0 | 0 |
| Total spill bytes written | 0 | 0 |

The candidate reports 2,132 fact blocks decoded, out of 2,132, against 1,684
out of 1,684 for the baseline, on the same replica with the same 61
segments. This study did not establish whether that is a change in what the
counter counts or in how many blocks are read. The fact scan's own time in
the two profiles is close (32.5 ms and 34.8 ms), and the whole query is
faster.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.6-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.6-tpch-candidate.json),
[default-spill target](q05-join-qualification/rel-0.1.6-q05-target.json) and
[repeated target](q05-join-qualification/rel-0.1.6-q05-target-repeat.json)
replays, each with every sample and its profile. The fresh-replica passes in
[the storage-scan qualification](storage-scan-qualification.md#tpc-h-sf1)
measure the same direction independently.

### 20M paired comparison

`bun run benchmark/run.ts` ran from a clean `v0.1.5` checkout and then from a
clean candidate checkout, one after the other, on one 8-vCPU host with a
local docker daemon (host fingerprint `61c4f184…`). Each tree was left
untouched during its run. Each engine container was limited to eight CPUs and
8 GiB, and Pintail's query-memory ceiling was 4 GiB. Neither tree's banked
MySQL reference matched this host, so each run measured its own. In every
run, all eight canonical queries and all novel-query families matched MySQL,
the harness gate passed, and both engines reported zero concurrency errors at
every client count.

The pair was run four times in all, in this order: baseline; a first
candidate run; the clean candidate run of record; a repeat of the baseline.
The first candidate run reused the MySQL reference the baseline had just
measured, which meant copying it into the candidate checkout and running with
the harness's dirty-tree override. The engine sources were untouched, but
that is not a clean checkout, so the candidate was run again from an
untouched checkout; that run is the one tabled first. The baseline was then
repeated to see how far a second run of the same build moves on this host.

The table uses the memo-disabled engine track of the first baseline run and
the clean candidate run, with fifteen measured samples after two warmups:

| Query | v0.1.5 median ms | 0.1.6 median ms | v0.1.5 min ms | 0.1.6 min ms | Median change |
|---|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.71 | 2.11 | 1.47 | 1.90 | **+23.4%** |
| Q2: Filtered count | 27.91 | 33.80 | 26.61 | 29.99 | **+21.1%** |
| Q3: Group by status | 92.57 | 108.97 | 89.68 | 94.84 | **+17.7%** |
| Q4: Region × status breakdown | 121.78 | 136.86 | 108.00 | 120.21 | **+12.4%** |
| Q5: Monthly revenue (2023) | 57.94 | 67.85 | 55.24 | 59.60 | **+17.1%** |
| Q6: Top 10 spenders | 291.35 | 340.10 | 285.35 | 296.80 | **+16.7%** |
| Q7: Regional analytics | 250.43 | 250.37 | 239.93 | 239.41 | −0.0% |
| Q8: Join users + orders | 190.75 | 210.63 | 177.53 | 183.36 | **+10.4%** |

That single pair overstates the change. The two baseline runs of the same
build differ by up to 13.9% on a median (Q3: 92.57 and 105.48 ms), so a
single pair on this host cannot separate a 10–20% median change from noise.
Pooling the two runs of each arm, thirty samples each:

| Query | v0.1.5 run medians ms | 0.1.6 run medians ms | v0.1.5 pooled median | 0.1.6 pooled median | v0.1.5 pooled min | 0.1.6 pooled min | Pooled median change | Pooled min change |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.71 / 1.88 | 2.01 / 2.11 | 1.83 | 2.08 | 1.47 | 1.81 | **+13.6%** | **+23.1%** |
| Q2: Filtered count | 27.91 / 30.03 | 29.34 / 33.80 | 29.32 | 31.09 | 26.61 | 27.60 | +6.0% | +3.7% |
| Q3: Group by status | 92.57 / 105.48 | 94.38 / 108.97 | 96.20 | 98.75 | 89.68 | 89.85 | +2.6% | +0.2% |
| Q4: Region × status breakdown | 121.78 / 115.04 | 117.60 / 136.86 | 116.36 | 120.75 | 108.00 | 112.51 | +3.8% | +4.2% |
| Q5: Monthly revenue (2023) | 57.94 / 58.80 | 60.68 / 67.85 | 58.07 | 63.31 | 55.13 | 58.83 | +9.0% | +6.7% |
| Q6: Top 10 spenders | 291.35 / 300.61 | 302.78 / 340.10 | 298.91 | 308.45 | 285.11 | 292.39 | +3.2% | +2.6% |
| Q7: Regional analytics | 250.43 / 255.14 | 259.48 / 250.37 | 250.71 | 254.12 | 232.51 | 239.41 | +1.4% | +3.0% |
| Q8: Join users + orders | 190.75 / 180.44 | 215.78 / 210.63 | 182.34 | 213.67 | 162.11 | 183.36 | **+17.2%** | **+13.1%** |

**Q8 is a regression.** Both candidate runs are slower than both baseline
runs, and the pooled minimum rose 13.1% with the pooled median. **Q1 is also
slower** in every candidate run, by about 0.3 ms on a query that takes under
2.2 ms, and its minimum rose as well. Q5 is slower by 9.0% pooled median and
6.7% pooled minimum, within this host's run-to-run spread but in the same
direction in every run. Q2, Q3, Q4, Q6 and Q7 moved less than the two
baseline runs differ from each other. On the memo track, the clean pair's
candidate medians are between 14.6% lower and 16.5% higher; those queries
take about 2 ms apart from Q6. None of this is attributed to a particular
commit.

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.6-eight-query-baseline.json),
[candidate](q05-join-qualification/rel-0.1.6-eight-query-candidate.json),
[first candidate run](q05-join-qualification/rel-0.1.6-eight-query-candidate-shared-reference.json)
and [baseline repeat](q05-join-qualification/rel-0.1.6-eight-query-baseline-repeat.json)
runs. The harness PASS covers exact answers and its memo-dashboard speed
threshold. It is not a cross-revision regression gate.

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. Its validation at `374d7510` passed with 1,948 oracle cases byte-exact
against MySQL 8.4, and 7,061 E2E checks passed with 0 failed, 6
documented-gap warnings and 49 skipped against both MySQL 8.4 and 8.0. The
commits between `374d7510` and the candidate only bank evidence; the engine
crates and the benchmark harness are identical.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Everything ran on 8-vCPU, 15 GiB cloud hosts with a local docker daemon,
  one host per workload, instead of the 32-logical-CPU build host and
  separate docker host of 0.1.5. The 20M benchmark still limits each engine
  container to eight CPUs and 8 GiB, which on these hosts is every CPU and
  more than half the memory, so the engines contend with the host's own
  processes more than they did on a larger docker host.
- The retained replica was built with a copy of `benchmark/run-tpch.ts`, kept
  outside the repository, that skipped the query suite and teardown and set
  the MySQL buffer pool itself before seeding. It uses the same schema,
  seed-42 generator and snapshot path. The session file was kept outside the
  repository.
- `benchmark/replay-tpch.ts`, `benchmark/run-tpch.ts` and `benchmark/run.ts`
  are the same in both trees; each arm of the 20M pair ran its own tree's
  copy.
- The default-spill target was repeated once, as described above.
- The 20M pair was run four times rather than twice, and the first candidate
  run used the dirty-tree override to share the baseline's freshly measured
  MySQL reference; see *20M paired comparison*. Neither tree's banked MySQL
  reference matched this host, so the other runs measured their own.

## Historical: 0.1.5 release requalification (superseded)

This section records the requalification for the 0.1.5 release, before the
0.1.6 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.5 stable release. The baseline is the
previous stable release, tag `v0.1.4`
(`a36e18abff0c9344a0dc14d30f159aac081b272e`). The candidate is the 0.1.5
release tree (`c7fde2b7cb2fdf473340d21c30924645a21899ec`). `v0.1.4` was cut
before the Q05 join change this file first qualified (`24d5049b`) merged, so
the baseline still has the old join order. The pair covers that change and
every other engine change between the two releases. It does not isolate any
single commit.

Both executables are release builds from clean detached checkouts, with the
dashboard prebuilt. Their SHA-256 digests are `2377a9de…` for the baseline and
`3a0b42c7…` for the candidate. The raw reports record them in full.

### Configuration and host

The Pintail server ran as a native process on the build host, which has 32
logical CPUs and 30 GiB of RAM. The harness MySQL 8.4 source ran in a
container on a separate docker host, with 16 logical CPUs and 60 GiB of RAM.
Both arms used a 4 GiB query-memory ceiling. `innodb_buffer_pool_size` on the
harness MySQL was raised to 4 GiB before seeding and was confirmed before
timing. The matched comparison allows 16 GiB of spill per query and 32 GiB
in total. The one-second target uses the default spill limits of 1 GiB and
8 GiB.

One SF1 replica (8,660,779 rows, 6,000,749 of them line items) was created
with the baseline executable and kept. Each executable was then started on
that replica in turn, one at a time, and replayed with
`benchmark/replay-tpch.ts`. Each replay runs the query against MySQL again and
compares the ordered answers exactly. Loading and snapshot time are excluded.
The four-query comparison uses one warmup and three measured runs. The target
uses two warmups and fifteen measured runs.

**The hosts were not idle.** Ten unrelated long-running containers ran on the
docker host for the whole study. One server process left behind by an earlier,
unrelated validation run also stayed alive on the build host, using on average
82.8% of one logical CPU when it appeared among the four busiest processes (315 of 369 samples). This study did not create that process and did not
stop it. No other harness or build ran during measurement. The
[load samples](q05-join-qualification/rel-0.1.5-host-load.json) were taken
every 15 seconds. They count whole-host load, including this study's own work.

### Measured TPC-H results (retained replica)

| Query | v0.1.4 median ms | 0.1.5 median ms | Speedup |
|---|---:|---:|---:|
| q01-pricing-summary | 5,233.13 | 3,551.02 | 1.47× |
| q03-shipping-priority | 3,578.71 | 254.17 | 14.08× |
| q05-local-supplier-volume | 31,950.63 | 319.32 | 100.06× |
| q10-returned-item-reporting | 2,568.35 | 327.43 | 7.84× |

Every sample in both arms matched MySQL exactly. The two arms also produced
identical answer and SQL hashes.

With the default spill limits, the candidate's fifteen Q05 samples have a
**318.84 ms median and a 347.18 ms p95**, and the slowest sample is 347.18 ms.
Every sample is under one second, and every answer is exact (answer SHA-256
`917d70a3…`, the same as the original study's).

The `EXPLAIN ANALYZE` profiles show the same shape as the original change
study:

| Q05 profile observation | v0.1.4 | 0.1.5 |
|---|---:|---:|
| Fact rows emitted to the intermediate join | 6,000,749 | 857,315 |
| Fact storage blocks decoded | 1,684 | 1,684 |
| Largest intermediate | 59,995,715 | — |
| Final joined rows | 6,869 | 6,869 |
| Output rows | 5 | 5 |
| Spill files | 32 | 0 |
| Total spill bytes written | 1,466,506,682 | 0 |

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.5-tpch-baseline.json),
[candidate](q05-join-qualification/rel-0.1.5-tpch-candidate.json) and
[default-spill target](q05-join-qualification/rel-0.1.5-q05-target.json)
replays, each with every sample and its profile. The fresh-replica passes in
[the storage-scan qualification](storage-scan-qualification.md#tpc-h-sf1-1)
measure the same direction independently.

### 20M paired comparison

`bun run benchmark/run.ts` ran from a clean `v0.1.4` checkout and then from a
clean candidate checkout, one after the other. Each tree was left untouched
during its run. Both runs used the same docker host, with host fingerprint
`2c89ea59…`. Each engine container was limited to eight CPUs and 8 GiB, and
Pintail's query-memory ceiling was 4 GiB. Each checkout reused the MySQL
reference already banked in its own tree: `v0.1.4`'s from 2026-09-09 and the
candidate's from 2026-09-24. Both references carry the same workload and host
fingerprints, and only Pintail samples are compared here. In both arms, all
eight canonical queries and all novel-query families matched MySQL, and both
engines reported zero concurrency errors at every client count.

The first candidate attempt stopped with no timings: the docker host ran out
of disk during the Pintail snapshot. That run's containers and volumes were
removed. Space was then freed in two ways: the gate's own preflight
reclamation (build cache and dangling images), and removal of one abandoned
per-run volume that an earlier benchmark run had left behind. The candidate
was then run again. The table below comes from that rerun.

The table uses the memo-disabled engine track, with fifteen measured samples
after two warmups:

| Query | v0.1.4 median ms | 0.1.5 median ms | v0.1.4 min ms | 0.1.5 min ms | Median change |
|---|---:|---:|---:|---:|---:|
| Q1: Full table count | 4.59 | 2.37 | 4.41 | 2.34 | −48.4% |
| Q2: Filtered count | 51.32 | 42.19 | 50.36 | 39.78 | −17.8% |
| Q3: Group by status | 132.28 | 182.99 | 127.29 | 164.43 | **+38.3%** |
| Q4: Region × status breakdown | 160.28 | 188.55 | 145.99 | 168.01 | **+17.6%** |
| Q5: Monthly revenue (2023) | 98.39 | 102.37 | 92.89 | 94.27 | +4.0% |
| Q6: Top 10 spenders | 448.47 | 477.44 | 438.88 | 457.46 | **+6.5%** |
| Q7: Regional analytics | 410.91 | 432.56 | 395.11 | 392.69 | **+5.3%** |
| Q8: Join users + orders | 376.18 | 309.63 | 353.08 | 259.99 | −17.7% |

**Q3 and Q4 are regressions.** Their minimums rose by 29.2% and 15.1% as
well as their medians. The release chain's own benchmark of the same
candidate tree on the same host, earlier the same day, measured Q3 at 173 ms
and Q4 at 194 ms, the same direction. The banked `v0.1.4` benchmark
measured 129 ms and 155 ms. Q6's median rose 6.5% and its minimum 4.2%.
Q7's median rose 5.3%, but its minimum held. Q1, Q2 and Q8 improved. On the
memo track, every candidate median is lower (−2% to −53%).

The raw reports are the
[baseline](q05-join-qualification/rel-0.1.5-eight-query-baseline.json) and
[candidate](q05-join-qualification/rel-0.1.5-eight-query-candidate.json)
runs. The harness PASS covers exact answers and its memo-dashboard speed
threshold. It is not a cross-revision regression gate.

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. That stable-profile run at `6bf9a853` passed with 1,908 oracle cases
byte-exact against MySQL 8.4, and 7,015 E2E checks passed with 0 failed, 29
documented-gap warnings and 44 skipped against both MySQL 8.4 and 8.0. The
commits between `6bf9a853` and the candidate only bank evidence; the engine
crates and the benchmark harness are identical.

### Deviations from the original procedure

- The pair is release against release, not one change's parent against that
  change.
- Pintail ran on a 32-logical-CPU build host and MySQL on a separate docker
  host. The original TPC-H measurements used one 16-logical-CPU host.
- Neither host was idle; see *Configuration and host*.
- The retained replica was built with a copy of `benchmark/run-tpch.ts`, kept
  outside the repository, that skipped the query suite and teardown. It uses
  the same schema, seed-42 generator and snapshot path. The session file was
  kept outside the repository and deleted afterwards.
- `benchmark/replay-tpch.ts` does not exist at `v0.1.4`, so the candidate
  tree's copy drove both arms. `benchmark/run-tpch.ts` and `benchmark/run.ts`
  are the same in both trees.

## Historical: original change qualification (superseded)

This section records the change study for the Q05 join fix, before the 0.1.5
requalification above. Its numbers describe those revisions only.

The baseline executable was built from `2dc08de1c8f8901544a1e5748e74598faa163bc0`,
whose engine sources are identical to its parent `28fb8320`. The candidate
executable was built from `24d5049be12b0dbf92125524d3eb5b7694ec6554`. Both arms
used a 4 GiB query-memory ceiling, a 4 GiB MySQL buffer pool and the same
spill settings as above. The measurement host had 16 logical CPUs and 60 GiB
of RAM, and no competing builds or harnesses ran during it.

| Query | Baseline median ms | Candidate median ms | Speedup |
|---|---:|---:|---:|
| q01-pricing-summary | 9,420.36 | 2,359.56 | 3.99× |
| q03-shipping-priority | 5,463.63 | 563.59 | 9.69× |
| q05-local-supplier-volume | 47,955.18 | 906.29 | 52.91× |
| q10-returned-item-reporting | 4,091.55 | 952.91 | 4.29× |

With default spill limits, Q05 had a 910.73 ms median and a 991.61 ms p95
over fifteen samples. The raw reports are the
[baseline](q05-join-qualification/tpch-baseline.json),
[candidate](q05-join-qualification/tpch-candidate.json) and
[target](q05-join-qualification/q05-target.json) replays. There are also
supplementary [baseline](q05-join-qualification/supplementary-baseline.json)
and [target](q05-join-qualification/supplementary-target.json) replays from a
busier 32-logical-CPU host.

That study's 20M pair ran on a shared 16-logical-CPU, 30 GiB host. It
compared control checkout `20ef46cc` with candidate checkout `ff0d54be`, and
measured an 8.2% Q4 median increase. See
[baseline](q05-join-qualification/eight-query-shared-baseline.json),
[candidate](q05-join-qualification/eight-query-shared-candidate.json) and
[load samples](q05-join-qualification/background-load.json). An earlier
[baseline report](q05-join-qualification/eight-query-baseline.json) is also
kept. Its final concurrency result was excluded because another oracle
overlapped it. That study's rc gate passed at `24d5049b`
([report](q05-join-rc.md)).

## Historical Q05 spill disclosure

The storage-scan baseline before the join fix failed SF1 Q05 with the default
1 GiB query spill allowance. The [original failed result](storage-scan-qualification/tpch-baseline-default-quota.json)
remains banked. With a 16 GiB allowance, the old plan finished in about 48
seconds, which did not make execution efficient. `v0.1.4` still has that
plan: at a 16 GiB allowance it writes the same 32 spill files and
1,466,506,682 bytes.

The old optimizer chose the first connected pair in a cyclic graph. That
created fanout across the dimension tables before the fact table was joined:
a 59,995,715-row customer/supplier intermediate, then a 12,066,680-row
dimension result, feeding a final join of 6,869 rows. The total bytes written
are neither the peak spill retained nor the smallest spill quota that would
suffice.

The fixed optimizer chooses lower estimated intermediate work. It folds
literal date intervals so the existing scan bounds apply, and it propagates
complete integer join membership through inner joins. It also avoids
expanding or copying packed payloads that are never used. Estimates never
authorize dropping a row. Membership rejection only uses a complete,
budgeted set, and the final join still checks every key and its residual
predicate. Unsupported paths keep their original execution. The fact scan
still decodes the same blocks. The speedup comes mainly from execution order
and payload handling, not from skipping more storage blocks.

## Correctness

The cyclic-join fixture computes its expected results independently, with
sparse selectivity, nullable keys and projected values. It checks exact
values before it asserts intermediate row counts. Additional tests cover
packed nulls, ENUM ordinals, scalar formatting, projection masks, duplicate
projections and literal date-interval bounds.

## Reproduction

Build baseline and candidate release binaries on Linux. Use the schema, the
seed-42 SF1 generator and the snapshot setup in `benchmark/run-tpch.ts` to
create an isolated synthetic source and replica. Keep the API token and
connection settings in a private session file outside the repository, in the
format given at the top of `benchmark/replay-tpch.ts`. Keep the same replica
between binaries, and run one server process at a time with no competing
builds or harnesses on the measurement host.

```sh
export PINTAIL_DISABLE_SETTLED_MEMO=1
export PINTAIL_QUERY_MEMORY_LIMIT_BYTES=4294967296
export PINTAIL_QUERY_SPILL_LIMIT_BYTES=17179869184
export PINTAIL_GLOBAL_SPILL_LIMIT_BYTES=34359738368
# Start the selected binary against the synthetic replica, then:
bun run benchmark/replay-tpch.ts --session /tmp/tpch-session.json \
  --revision "$ENGINE_REVISION" --pid "$PINTAIL_PID" \
  --runs 3 --warmups 1 --analyze --out /tmp/tpch-comparison.json
# Restart the candidate with the default spill limits (1 GiB / 8 GiB), then:
bun run benchmark/replay-tpch.ts --session /tmp/tpch-session.json \
  --revision "$ENGINE_REVISION" --pid "$PINTAIL_PID" \
  --queries q05-local-supplier-volume --runs 15 --warmups 2 \
  --target-ms 1000 --out /tmp/q05-target.json
```

For the canonical 20M eight-query comparison, run `bun run benchmark/run.ts`
from clean baseline and candidate checkouts, one after the other. Leave each
checkout untouched until the harness exits. For the complete correctness gate,
run `bun run scripts/validate.ts --profile rc`. A subset is not that gate.
