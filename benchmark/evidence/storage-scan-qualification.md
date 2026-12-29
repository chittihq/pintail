# Storage scan qualification

This change caches immutable block directories and reuses predicate columns
that are already decoded when the output projection is identical. It changes
no on-disk format. How much it helps depends on the scan shape. Wide
arithmetic is not expected to get faster from avoiding a small amount of
storage work.

## 0.1.10 release requalification

This evidence was re-run for the 0.1.10 stable release. The baseline is the
previous stable release, tag `v0.1.9` (tag object
`b5e4e49cbdcfe1ddde077167ed290303b4cfe4c3`, commit
`f5df6a8371fc5944b9431ab535436bb8c3d56006`). The candidate is the 0.1.10
release tree (`d276017ac8d9128966491dbae08b1647d71d4137`); only evidence,
docs and the version follow it. The answers are identical. **By a rule fixed
beforehand none of the eight 20M queries is slower**, over HTTP or over the
MySQL protocol, in either of two runs, and no ratio reaches the 1.03 from
which this study lists a difference as open. The store scan probe is 1% to 7%
faster. Both releases write segment format 8.

**Compare the two arms only inside one table.** The probes, the TPC-H passes
and the alternating 20M runs were made on one 16-vCPU cloud host (31 GiB of
RAM, `/dev/kvm` present) with a local docker daemon. The host names its
processor only "AMD EPYC"; `/proc/cpuinfo` gives cpu family 26, model 68. The
two harness pairs were made on the host of the
[Q05 requalification](q05-join-qualification.md), a machine of the same kind.
No figure is compared between hosts, or with the earlier studies below.

The executables of the probes and of TPC-H are plain release builds from
clean detached checkouts, each with its own target directory, both with Rust
1.99.0. They were built before the measurements on another machine, and their
digests were checked on this host. Pintail's are `7aa5b341…` (baseline) and
`f54842da…` (candidate); the probe digests are in the
[JSON](storage-scan-qualification.json). The host was accepted by the check of
the 0.1.9 study, made before any measurement: no other container running, and
two runs of the unchanged baseline scan probe within 3% of each other in every
case. They differed by at most 1.4%. The measurements then ran strictly one
after another. The host's own management agents ran beside them
([load samples](storage-scan-qualification/rel-0.1.10-host-load.json), one
every 15 seconds).

Fourteen other hosts, on which other guests took little time, failed that
check and were given up before anything was measured on them. Each had up to
four attempts; the best attempts differed by 3.0%, just above the limit, to
37%. Six of them were checked while their disks were still being filled, which
may have disturbed the check. The host used here passed at the third attempt
when it was chosen, and at the first when the study began.

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.9` probe and then opened by both
executables, baseline first. Both checked every returned value, and its
order, against independently generated expected rows, including a check that
no trailing rows were missing. The four answer files match byte for byte
(`cmp`), and their SHA-256 digests are identical to those of the original
study and of every requalification since.

The fixture has 39 segments and 1,501,693,860 bytes in its directory, the
manifest and WAL included, in segment format 8. Neither executable changed it:
the SHA-256 digest of every file is the same before and after both probes
([listing](storage-scan-qualification/rel-0.1.10-fixture-files.txt)).

| Selection / projection | Returned rows | v0.1.9 decoded | 0.1.10 decoded | v0.1.9 pruned | 0.1.10 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,221 | 1,221 | 3,648 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,452 | 1,452 | 18,024 | 18,024 |
| Null predicate, reordered mixed output | 822,359 | 4,884 | 4,884 | 14,592 | 14,592 |
| No matches | 0 | 1,221 | 1,221 | 18,255 | 18,255 |

Both arms report the same counters, and they are the ones the 0.1.9 study
measured. Both arms then also read a fixture in format 7, which `v0.1.7` wrote
anew for this study, with the same digests, the same counters and no file
changed. Raw output:
[baseline](storage-scan-qualification/rel-0.1.10-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.10-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.10-adversarial-answers.sha256);
for format 7
[baseline](storage-scan-qualification/rel-0.1.10-format7-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.10-format7-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.10-format7-adversarial-answers.sha256).

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.9` probe seeded (20
segments, format 8, 86,117,771 bytes, unchanged after both rounds). Each
probe runs two warmups and seven measured iterations, with SQL settled-result
memoization disabled, and checks every expected result. This is warm-cache
evidence. Two rounds ran, and in each all baseline probes ran before any
candidate probe. The table is the second round, as in the 0.1.9 study. The
last two columns give what one unchanged build differs from itself between the
two rounds, on the median:

| Probe | Case | v0.1.9 median ms | 0.1.10 median ms | v0.1.9 min ms | 0.1.10 min ms | Speedup | First round's speedup | v0.1.9 between rounds | 0.1.10 between rounds |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| scan | narrow-last | 11.681 | 11.264 | 11.370 | 11.223 | 1.04× | 1.04× | +1% | +1% |
| scan | wide | 227.378 | 217.313 | 225.960 | 216.988 | 1.05× | 1.03× | 0% | −1% |
| scan | text-all | 7.467 | 6.961 | 7.362 | 6.942 | 1.07× | 1.06× | +1% | 0% |
| scan | text-selective | 7.488 | 7.017 | 7.418 | 7.010 | 1.07× | 1.06× | +1% | 0% |
| scan | mixed-selective | 60.209 | 59.573 | 59.983 | 59.470 | 1.01× | 1.01× | 0% | 0% |
| query | numeric-filter | 1.750 | 1.720 | 1.695 | 1.710 | 1.02× | **0.87×** | +4% | −11% |
| query | text-filter | 1.236 | 1.238 | 1.156 | 1.192 | 1.00× | 1.02× | 0% | +1% |
| query | text-all | 1.543 | 1.563 | 1.423 | 1.341 | **0.99×** | 1.34× | −5% | +28% |
| query | wide-expression | 8,498.625 | 8,526.880 | 8,422.262 | 8,490.108 | 1.00× | 1.00× | −1% | 0% |

Every result value and every decoded-block count is identical in both arms.
The scan probe was repeated at the end, interleaved: twelve rounds with each
build twice in every round and the order reversed each time
([samples](storage-scan-qualification/rel-0.1.10-uniform-scan-interleaved.txt)):

| Case | v0.1.9 median ms | 0.1.10 median ms | Ratio | Rounds slower | Two runs of one build |
|---|---:|---:|---:|---:|---:|
| narrow-last | 11.562 | 11.130 | 0.964 | 0 of 12 | 1.005 / 0.992 |
| wide | 228.731 | 218.569 | 0.960 | 0 of 12 | 0.995 / 0.998 |
| text-all | 7.413 | 6.982 | 0.946 | 2 of 12 | 1.000 / 0.988 |
| text-selective | 7.492 | 7.067 | 0.941 | 1 of 12 | 1.002 / 0.990 |
| mixed-selective | 60.404 | 59.868 | 0.991 | 2 of 12 | 0.998 / 0.993 |

**The scan probe is faster in 0.1.10**: by 3% to 7% on the first four cases in
both rounds and by 4% to 6% interleaved, where two runs of one build differ by
at most 1.2%, and by 1% on mixed-selective. The cause was not looked for, and
the 20M queries below do not show a gain of that size. **No change is claimed
for the query probe.** Its numeric-filter read 13% slower in 0.1.10 in the first
round and 2% faster in the second, and its text-all 34% faster and then 1%
slower; both take less than 2 ms.

Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.10-uniform-scan-baseline-repeat.txt),
[scan candidate](storage-scan-qualification/rel-0.1.10-uniform-scan-candidate-repeat.txt),
[query baseline](storage-scan-qualification/rel-0.1.10-uniform-query-baseline-repeat.txt),
[query candidate](storage-scan-qualification/rel-0.1.10-uniform-query-candidate-repeat.txt);
first round without the `-repeat` suffix.

### TPC-H SF1

The two binaries alternated for three passes each, baseline first. Every pass
loaded a fresh replica of 8,660,779 rows across eight tables (6,000,749 line
items). Each of the four supported queries ran once per replica, in a fixed
order, with settled-result memoization disabled. All **24 comparisons were
byte-exact against MySQL 8.4.13**. This is the repository's four-query
workload, not the full 22-query suite. Both arms used a 16 GiB per-query and
32 GiB process spill allowance and a 4 GiB query-memory ceiling, and both ran
under the candidate tree's harness, which is the same in the baseline tree.
MySQL's buffer pool was raised to 4 GiB in every pass and read back before
the queries
([watcher log](storage-scan-qualification/rel-0.1.10-tpch-buffer-pool.txt)).

| Query | v0.1.9 median ms | 0.1.10 median ms | Speedup | v0.1.9 samples ms | 0.1.10 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 110 | 99 | 1.11× | 132 / 108 / 110 | 92 / 99 / 103 |
| q03-shipping-priority | 46 | 44 | 1.05× | 45 / 46 / 46 | 44 / 45 / 42 |
| q05-local-supplier-volume | 124 | 116 | 1.07× | 118 / 124 / 148 | 116 / 119 / 114 |
| q10-returned-item-reporting | 150 | 154 | 0.97× | 149 / 150 / 157 | 180 / 149 / 154 |

**No change is claimed.** There is one sample per load. The samples of the two
arms overlap on q03, q05 and q10. Those of q01 do not, and are lower in 0.1.10.
The Q05 requalification replays the same four queries on warmed replicas.
Raw pass reports are
`storage-scan-qualification/rel-0.1.10-tpch-{baseline,candidate}-{1,2,3}.json`.
The command is the one in the 0.1.5 section below.

### Both builds side by side, alternating

As in the 0.1.9 study, this carries the 20M comparison. Both release images,
profile-guided as each tree's Dockerfile builds them, were loaded side by side,
each server with a replica it had copied itself from one MySQL, with 8 CPUs, 8
GiB, a 4 GiB query ceiling and the memo disabled. **A third server runs the
baseline's image a second time** on a replica of its own, so its column shows
what one build differs from itself. Each query ran two warmups and 15 samples
over HTTP, then the same over the MySQL wire protocol, on one server and then
on the next. The order was reversed every round, for 16 rounds. The whole
measurement was made twice, the second time on fresh replicas with the servers
loaded and started in the reverse order.

The rule is that of the 0.1.9 study: in each round the ratio of the two builds'
medians is taken, and 0.1.10 counts as slower on a query when the median of the
16 ratios is above 1.10, at least 12 rounds point that way, and the result lies
outside what the second copy of the baseline shows. A median ratio from 1.03 to
1.10 is listed as not settled by this study.

In both runs all three servers had merged their fact table to 107 segments
before the first round, and no count changed during the rounds. CPU steal was
at most 2.5% in any block of the first run and 4.5% in the second, and at most
0.2% in any whole round of the second. Before the first round every query's
answer was equal on all three servers. After the second run MySQL 8.4.13
answered the eight queries over the same source, and the answers of all three
servers were equal to its answers
([check](storage-scan-qualification/rel-0.1.10-alternating-mysql-answers.json)).
Q3 orders by a count that is the same in all five rows, so its rows were
compared without regard to their order; the others were compared in order.

First run:

| Query | v0.1.9 HTTP ms | 0.1.10 HTTP ms | Ratio | Rounds slower | Second v0.1.9 copy, ratio | v0.1.9 wire ms | 0.1.10 wire ms | Ratio | Rounds slower | Second v0.1.9 copy, ratio |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.44 | 0.45 | 1.01 | 9 | 0.91 | 0.14 | 0.13 | 0.96 | 6 | 1.02 |
| Q2: Filtered count | 1.89 | 1.82 | 0.96 | 5 | 0.94 | 1.49 | 1.43 | 0.96 | 3 | 0.99 |
| Q3: Group by status | 9.39 | 9.37 | 0.98 | 6 | 0.97 | 8.78 | 8.85 | 0.99 | 7 | 1.03 |
| Q4: Region × status breakdown | 13.20 | 13.17 | 1.00 | 8 | 0.98 | 12.35 | 12.24 | 0.98 | 5 | 1.01 |
| Q5: Monthly revenue (2023) | 11.48 | 11.66 | 0.99 | 7 | 0.99 | 10.64 | 10.74 | 1.00 | 9 | 0.97 |
| Q6: Top 10 spenders | 20.81 | 20.53 | 0.98 | 7 | 1.00 | 20.54 | 21.07 | 1.01 | 9 | 1.07 |
| Q7: Regional analytics | 32.60 | 31.88 | 1.00 | 7 | 0.97 | 31.28 | 31.68 | 1.02 | 10 | 1.01 |
| Q8: Join users + orders | 14.24 | 14.19 | 1.01 | 9 | 1.00 | 13.08 | 13.04 | 1.00 | 8 | 0.99 |

Second run:

| Query | v0.1.9 HTTP ms | 0.1.10 HTTP ms | Ratio | Rounds slower | Second v0.1.9 copy, ratio | v0.1.9 wire ms | 0.1.10 wire ms | Ratio | Rounds slower | Second v0.1.9 copy, ratio |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.43 | 0.41 | 0.93 | 7 | 1.01 | 0.13 | 0.13 | 0.99 | 7 | 0.97 |
| Q2: Filtered count | 1.80 | 1.78 | 1.00 | 7 | 1.00 | 1.44 | 1.40 | 0.98 | 6 | 0.98 |
| Q3: Group by status | 9.39 | 9.49 | 1.00 | 9 | 1.00 | 8.73 | 8.89 | 1.01 | 9 | 0.98 |
| Q4: Region × status breakdown | 13.26 | 13.15 | 1.00 | 7 | 1.00 | 12.60 | 12.23 | 0.97 | 3 | 0.98 |
| Q5: Monthly revenue (2023) | 11.59 | 11.69 | 1.01 | 11 | 0.99 | 10.86 | 10.91 | 1.02 | 9 | 0.99 |
| Q6: Top 10 spenders | 22.82 | 22.05 | 0.99 | 7 | 0.95 | 21.65 | 21.82 | 0.98 | 5 | 0.96 |
| Q7: Regional analytics | 31.95 | 32.46 | 1.01 | 9 | 0.98 | 31.50 | 32.09 | 1.01 | 9 | 0.99 |
| Q8: Join users + orders | 13.98 | 13.99 | 0.99 | 7 | 0.99 | 12.94 | 13.15 | 1.03 | 11 | 1.08 |

**No query is slower by the rule, and none is left open.** The ratios of 0.1.10
lie between 0.93 and 1.03 (at most 1.027), those of the second copy of v0.1.9
between 0.91 and 1.08. Q1 over HTTP, which the 0.1.9 study found slower in one
of its runs, reads 1.01 and 0.93. No improvement is claimed for any query
either.

At 16 clients on the mixed Q2–Q8 workload, three runs of ten seconds per
server, `v0.1.9` completed 265, 266 and 273 queries per second in the first run
and 262, 242 and 234 in the second; 0.1.10 269, 265 and 275, then 269, 257 and
254; the second copy of `v0.1.9` 269, 265 and 268, then 265, 258 and 254. There
were no errors. A follow-up on the servers of the second run measured that
workload alone, ten seconds a block, six rounds, the order reversed every
round. Medians of the six rounds:

| Clients | v0.1.9 queries/s | 0.1.10 queries/s | Second v0.1.9 copy | v0.1.9 p95 ms | 0.1.10 p95 ms | Second copy p95 ms | 0.1.10 / v0.1.9, by round | Rounds lower |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 65.8 | 65.8 | 65.0 | 31.6 | 32.4 | 32.8 | 0.99 | 5 of 6 |
| 8 | 148.3 | 147.6 | 146.8 | 123.1 | 119.9 | 119.8 | 1.00 | 3 of 6 |
| 16 | 271.8 | 276.8 | 276.4 | 134.6 | 134.8 | 132.4 | 1.02 | 2 of 6 |

The mixed workload is the same in both releases at every client count. The
0.1.9 study had left 5% and 7% at 8 and 16 clients open for its own pair.

Raw samples in the order they were taken:
[first run](storage-scan-qualification/rel-0.1.10-alternating-1.jsonl),
[second run](storage-scan-qualification/rel-0.1.10-alternating-2.jsonl),
[mixed workload](storage-scan-qualification/rel-0.1.10-mixed.jsonl). The
ClickHouse rows of the last file are not used: that server held only the fact
table, and its Q8 failed every time.

### Canonical eight-query benchmark

`bun run benchmark/run.ts` was not run on this host: it needs MySQL's own
times from the host it runs on, which take about an hour to measure. The four
runs here are those of the Q05 requalification, made on its host in two
pairs: baseline, candidate; and later candidate, baseline. In all of them
each engine container was limited to 8 CPUs and 8 GiB, Pintail's query
ceiling was 4 GiB, and each query ran two warmups followed by 15 measured
iterations. All four gates passed with answers equal to MySQL's, and both
engines reported zero concurrency errors at every client count. The four runs
reused one MySQL reference through the harness's dirty-tree override; that
file was the only difference to their commits. It was measured on that host
while other work was running, so the reports' MySQL times, and every ratio
against MySQL in them, are not a fair measurement. Only its answers count.

Memo-disabled engine track, 15 samples per arm. ClickHouse's column is the
same comparison for an engine whose image, data and settings did not change.

First pair, baseline first:

| Query | v0.1.9 median ms | 0.1.10 median ms | Change | v0.1.9 wire median ms | 0.1.10 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.94 | 0.81 | −13.8% | 0.45 | 0.59 | +31.1% | +35.6% | 196 / 196 |
| Q2: Filtered count | 2.36 | 2.91 | +23.3% | 2.16 | 3.42 | +58.3% | +45.0% | 196 / 196 |
| Q3: Group by status | 12.70 | 23.38 | +84.1% | 10.82 | 24.37 | +125.2% | +69.7% | 196 / 196 |
| Q4: Region × status breakdown | 15.84 | 45.53 | +187.4% | 11.52 | 33.08 | +187.2% | +89.1% | 196 / 196 |
| Q5: Monthly revenue (2023) | 9.05 | 25.08 | +177.1% | 7.76 | 23.28 | +200.0% | +57.8% | 196 / 196 |
| Q6: Top 10 spenders | 31.75 | 53.18 | +67.5% | 31.28 | 56.31 | +80.0% | +10.0% | 196 / 196 |
| Q7: Regional analytics | 31.87 | 66.71 | +109.3% | 39.77 | 53.65 | +34.9% | +31.9% | 195 / 195 |
| Q8: Join users + orders | 21.12 | 23.31 | +10.4% | 18.78 | 26.47 | +41.0% | +32.9% | 195 / 194 |

Second pair, candidate first:

| Query | v0.1.9 median ms | 0.1.10 median ms | Change | v0.1.9 wire median ms | 0.1.10 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.80 | 0.54 | −32.5% | 0.33 | 0.20 | −39.4% | −36.8% | 196 / 198 |
| Q2: Filtered count | 2.26 | 2.20 | −2.6% | 1.91 | 2.20 | +15.2% | −28.4% | 196 / 198 |
| Q3: Group by status | 11.68 | 11.15 | −4.5% | 12.14 | 10.33 | −14.9% | −15.0% | 196 / 198 |
| Q4: Region × status breakdown | 23.98 | 11.77 | −50.9% | 18.22 | 14.85 | −18.5% | −27.4% | 196 / 198 |
| Q5: Monthly revenue (2023) | 11.04 | 9.23 | −16.4% | 9.57 | 9.16 | −4.3% | −5.3% | 196 / 198 |
| Q6: Top 10 spenders | 23.83 | 26.44 | +10.9% | 27.46 | 19.00 | −30.8% | −19.0% | 195 / 198 |
| Q7: Regional analytics | 35.75 | 27.79 | −22.3% | 31.11 | 25.17 | −19.1% | −16.2% | 195 / 198 |
| Q8: Join users + orders | 17.86 | 14.20 | −20.5% | 16.39 | 13.11 | −20.0% | −19.5% | 194 / 197 |

**The first pair reads 0.1.10 much slower, by up to 187%, and the second reads
it faster on seven of eight queries over HTTP.** During the first pair's run of
0.1.10 other guests took 6.4% of that host's time on average, 20% at most, and
ClickHouse was 10% to 89% slower as well. The pairs say nothing about the
releases; the alternating runs above, on a host without that disturbance, do.
The mixed workload at 16 clients reads 191 and 219 queries per second for
`v0.1.9` against 183 and 232 for 0.1.10.

The raw reports, in the order they ran, are
[baseline](storage-scan-qualification/rel-0.1.10-eight-query-baseline.json),
[candidate](storage-scan-qualification/rel-0.1.10-eight-query-candidate.json),
[candidate repeat](storage-scan-qualification/rel-0.1.10-eight-query-candidate-repeat.json)
and [baseline repeat](storage-scan-qualification/rel-0.1.10-eight-query-baseline-repeat.json).
The harness PASS covers exact answers and its memo-dashboard speed threshold.
It is not a cross-revision regression gate.

### Release gate

The release gate produced the correctness evidence separately; it was not
re-run here. On the candidate commit itself its fixed MySQL oracle corpus
passed (4,509 cases against MySQL 8.4.13), and its E2E ledgers record 8,479
checks passed with 0 failed, 4 documented-gap warnings and 49 skipped on
both MySQL 8.4 and 8.0.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- The two harness 20M pairs were made on the Q05 study's host, not on this
  one. The alternating measurement, made twice here, takes their place on
  this host.
- The alternating measurement's third server is a second copy of the
  baseline, as in the 0.1.9 study. It was not repeated after a long idle time.
- Both arms also read a format-7 fixture, seeded anew.
- The interleaved repeat of the store scan probe and the follow-up of the
  mixed workload were part of the plan this time.
- MySQL was told not to use the index on `user_id` for Q6 and Q8 when its
  answers were taken for the alternating runs. That changes how long it takes
  and not what it answers. A first attempt without it was equal on Q1 to Q5
  and then ended, because the connections of the rounds had been closed while
  MySQL worked; all eight were then compared from the start.
- Finished raw files were packed on the host for a few seconds during the
  third or fourth round of the second alternating run.

## Skip condition

The directory records each block's half-open physical row interval. The
interval comes from the on-disk block row counts and is checked against the
segment row count. The reader validates that the requested ranges are
ordered and do not overlap. It skips ranges that end before a block, and
decodes the block exactly when the next range intersects it. If that range
starts at or beyond the block's end, every later range starts even farther
along and cannot intersect the block either. Predicate evaluation supplies
the selected ranges before any projected block is considered. The
adversarial comparisons in each requalification test that whole path, including ranges that
cross scan boundaries and partial blocks.

## Historical: 0.1.9 release requalification (superseded)

This section records the requalification for the 0.1.9 release, before the
0.1.10 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.9 stable release. The baseline is the
previous stable release, tag `v0.1.8` (tag object
`575948bfc1308555aedb6b817b3104e360df1d28`, commit
`b8d28fd8c7e55ed8c0bd62aa8bbba6ac9a229d6a`). The candidate is the 0.1.9
release tree (`f2997d9d15587ae85bb2865cfcdbde07a1e4e7cd`); only
evidence, docs and the version follow it. 0.1.9 is a
release of correctness fixes, so the expected result is no change. The answers
are identical. By a rule fixed beforehand one of the eight 20M queries is
slower, Q1 over HTTP, by about 0.05 ms and in one of two runs; no other is.
What stays open is named in each section. Both releases
write segment format 8. A first round of this study measured an earlier tree,
before wrong answers were fixed in the SQL binder; none of its figures is used
here.

**Compare the two arms only inside one table.** The probes, the TPC-H passes
and the alternating 20M runs were made on one 16-vCPU cloud host (AMD EPYC,
31 GiB of RAM, `/dev/kvm` present) with a local docker daemon. The two
harness pairs were made on the host of the
[Q05 requalification](q05-join-qualification.md), a machine of the same kind.
No figure is compared between hosts, or with the earlier studies below.

The executables of the probes and of TPC-H are plain release builds from
clean detached checkouts, each with its own target directory, both with Rust
1.99.0. They were built before the measurements on other machines, and
their digests were checked on this host. Pintail's are `0e3baa4d…` (baseline) and
`7c442850…` (candidate); the probe digests are in the
[JSON](storage-scan-qualification.json). The host was accepted by a check
made before any measurement: no other container running, and two runs of the
unchanged baseline scan probe within 3% of each other in every case. The
measurements then ran strictly one after another. The host's own management
agents ran beside them
([load samples](storage-scan-qualification/rel-0.1.9-host-load.json), one
every 15 seconds).

Three other hosts were given up before anything was measured on them, because
one unchanged build differed from itself there by 20% to 70%.

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.8` probe and then opened by both
executables, baseline first. Both checked every returned value, and its
order, against independently generated expected rows, including a check that
no trailing rows were missing. The four answer files match byte for byte
(`cmp`), and their SHA-256 digests are identical to those of the original
study and of every requalification since.

The fixture has 39 segments and 1,501,693,860 bytes in its directory, the
manifest and WAL included. It is in segment format 8, which the 0.1.8 study's
probes did not read. Neither executable changed it: the SHA-256 digest of
every file is the same before and after both probes
([listing](storage-scan-qualification/rel-0.1.9-fixture-files.txt)).

| Selection / projection | Returned rows | v0.1.8 decoded | 0.1.9 decoded | v0.1.8 pruned | 0.1.9 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,221 | 1,221 | 3,648 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,452 | 1,452 | 18,024 | 18,024 |
| Null predicate, reordered mixed output | 822,359 | 4,884 | 4,884 | 14,592 | 14,592 |
| No matches | 0 | 1,221 | 1,221 | 18,255 | 18,255 |

Both arms report the same counters, and they are the ones the 0.1.8 study
measured. Both arms then also read the 0.1.8 study's own fixture, which
`v0.1.7` wrote in format 7, with the same digests, the same counters and no
file changed. Raw output:
[baseline](storage-scan-qualification/rel-0.1.9-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.9-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.9-adversarial-answers.sha256);
for format 7
[baseline](storage-scan-qualification/rel-0.1.9-format7-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.9-format7-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.9-format7-adversarial-answers.sha256).

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.8` probe seeded (20
segments, format 8, 86,117,771 bytes, unchanged after both rounds). Each
probe runs two warmups and seven measured iterations, with SQL settled-result
memoization disabled, and checks every expected result. This is warm-cache
evidence. Two rounds ran, and in each all baseline probes ran before any
candidate probe. The table is the second round, as in the 0.1.8 study. The
last two columns give what one unchanged build differs from itself between the
two rounds, on the median:

| Probe | Case | v0.1.8 median ms | 0.1.9 median ms | v0.1.8 min ms | 0.1.9 min ms | Speedup | First round's speedup | v0.1.8 between rounds | 0.1.9 between rounds |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| scan | narrow-last | 14.751 | 16.436 | 14.545 | 15.244 | **0.90×** | **0.96×** | −5% | +1% |
| scan | wide | 314.688 | 359.085 | 305.183 | 314.451 | **0.88×** | 1.00× | +2% | +17% |
| scan | text-all | 10.496 | 11.740 | 9.961 | 10.988 | **0.89×** | 1.07× | +3% | +23% |
| scan | text-selective | 10.541 | 10.531 | 10.224 | 10.132 | 1.00× | 1.12× | −2% | +9% |
| scan | mixed-selective | 90.363 | 91.037 | 87.742 | 83.496 | **0.99×** | 1.08× | +3% | +13% |
| query | numeric-filter | 5.048 | 2.474 | 2.913 | 2.360 | 2.04× | **0.85×** | +90% | −21% |
| query | text-filter | 2.527 | 1.672 | 2.429 | 1.508 | 1.51× | 1.38× | +1% | −8% |
| query | text-all | 2.470 | 2.001 | 2.389 | 1.894 | 1.23× | 1.21× | −16% | −17% |
| query | wide-expression | 11,597.177 | 10,868.593 | 11,164.847 | 10,323.679 | 1.07× | 1.07× | −9% | −9% |

Every result value and every decoded-block count is identical in both arms.
**No change is claimed.** Only narrow-last is slower in both rounds, by 4% and
11%, where one build moves by up to 5% between them. The scan probe was
therefore repeated at the end, interleaved: twelve rounds with each build
twice in every round and the order reversed each time. There narrow-last reads
1.01 times the baseline, two runs of one build differ by 1% to 3%, and the
other four cases read 0.95 to 0.99
([samples](storage-scan-qualification/rel-0.1.9-uniform-scan-interleaved.txt)).
wide and text-all are 14% and 12% slower in the second round and not in the
first; numeric-filter is 18% slower in the first and faster in the second. The
rounds of the baseline alone differ by up to 90% on that case.

Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.9-uniform-scan-baseline-repeat.txt),
[scan candidate](storage-scan-qualification/rel-0.1.9-uniform-scan-candidate-repeat.txt),
[query baseline](storage-scan-qualification/rel-0.1.9-uniform-query-baseline-repeat.txt),
[query candidate](storage-scan-qualification/rel-0.1.9-uniform-query-candidate-repeat.txt);
first round without the `-repeat` suffix.

### TPC-H SF1

The two binaries alternated for three passes each, baseline first. Every pass
loaded a fresh replica of 8,660,779 rows across eight tables (6,000,749 line
items). Each of the four supported queries ran once per replica, in a fixed
order, with settled-result memoization disabled. All **24 comparisons were
byte-exact against MySQL 8.4.13**. This is the repository's four-query
workload, not the full 22-query suite. Both arms used a 16 GiB per-query and
32 GiB process spill allowance and a 4 GiB query-memory ceiling, and both ran
under the candidate tree's harness, which is the same in the baseline tree.
MySQL's buffer pool was raised to 4 GiB in every pass and read back before
the queries
([watcher log](storage-scan-qualification/rel-0.1.9-tpch-buffer-pool.txt)).

| Query | v0.1.8 median ms | 0.1.9 median ms | Speedup | v0.1.8 samples ms | 0.1.9 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 925 | 950 | 0.97× | 925 / 121 / 1217 | 950 / 1441 / 381 |
| q03-shipping-priority | 312 | 105 | 2.97× | 1501 / 55 / 312 | 58 / 119 / 105 |
| q05-local-supplier-volume | 244 | 249 | 0.98× | 2883 / 238 / 244 | 253 / 233 / 249 |
| q10-returned-item-reporting | 312 | 362 | 0.86× | 778 / 312 / 297 | 208 / 362 / 444 |

**No change is claimed.** There is one sample per load, taken seconds after
it, while the host still wrote the load to its disk. One build differs from
itself by ten times on q01 and 27 times on q03, and the samples of the two
arms overlap on every query. This table shows that the answers are exact and
says nothing about speed. The Q05 requalification replays the same four
queries on warmed replicas.
Raw pass reports are
`storage-scan-qualification/rel-0.1.9-tpch-{baseline,candidate}-{1,2,3}.json`.
The command is the one in the 0.1.5 section below.

### Both builds side by side, alternating

This is the measurement the 0.1.8 study added, and here it carries the 20M
comparison. Both release images, profile-guided as each tree's Dockerfile
builds them, were loaded side by side, each server with a replica it had
copied itself from one MySQL, with 8 CPUs, 8 GiB, a 4 GiB query ceiling and
the memo disabled. **A third server runs the baseline's image a second time**
on a replica of its own, so its column shows what one build differs from
itself. Each query ran two warmups and 15 samples over HTTP, then the same
over the MySQL wire protocol, on one server and then on the next. The order
was reversed every round, for 16 rounds. The whole measurement was made
twice, the second time on fresh replicas with the servers loaded and started
in the reverse order.

The rule was fixed before any figure was seen: in each round the ratio of the
two builds' medians is taken, and 0.1.9 counts as slower on a query when the
median of the 16 ratios is above 1.10, at least 12 rounds point that way, and
the result lies outside what the second copy of the baseline shows. A median
ratio from 1.03 to 1.10 is listed as not settled by this study.

In both runs all three servers had merged their fact table to 107 segments
before the first round, and no count changed during the rounds. CPU steal was
at most 1.9% in any block of the first run and 4.0% in the second. Before the
first round every query's answer was equal on all three servers. After the
second run MySQL 8.4.13 answered the eight queries over the same source, and
both builds' answers from both runs were equal to its answers
([check](storage-scan-qualification/rel-0.1.9-alternating-mysql-answers.json)).
Q3 orders by a count that is the same in all five rows, so its rows were
compared without regard to their order; the others were compared in order.

First run:

| Query | v0.1.8 HTTP ms | 0.1.9 HTTP ms | Ratio | Rounds slower | Second v0.1.8 copy, ratio | v0.1.8 wire ms | 0.1.9 wire ms | Ratio | Rounds slower | Second v0.1.8 copy, ratio |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.48 | 0.52 | **1.07** | 12 | 1.01 | 0.18 | 0.18 | 1.00 | 8 | 0.93 |
| Q2: Filtered count | 2.41 | 2.39 | **1.03** | 9 | 0.96 | 1.99 | 2.05 | 1.03 | 9 | 0.97 |
| Q3: Group by status | 10.00 | 9.96 | 1.01 | 9 | 1.00 | 9.34 | 9.39 | 1.00 | 8 | 0.97 |
| Q4: Region × status breakdown | 14.76 | 14.61 | 0.98 | 4 | 0.98 | 13.81 | 13.38 | 0.98 | 5 | 1.01 |
| Q5: Monthly revenue (2023) | 14.48 | 14.16 | 0.95 | 5 | 0.97 | 13.52 | 13.37 | 0.99 | 6 | 1.00 |
| Q6: Top 10 spenders | 21.50 | 20.80 | 0.99 | 8 | 1.08 | 20.65 | 20.88 | 1.02 | 10 | 1.02 |
| Q7: Regional analytics | 41.72 | 43.64 | 1.02 | 10 | 1.04 | 42.03 | 42.83 | 1.02 | 12 | 1.01 |
| Q8: Join users + orders | 17.86 | 18.06 | 1.01 | 10 | 0.98 | 17.07 | 17.18 | 1.03 | 9 | 0.99 |

Second run:

| Query | v0.1.8 HTTP ms | 0.1.9 HTTP ms | Ratio | Rounds slower | Second v0.1.8 copy, ratio | v0.1.8 wire ms | 0.1.9 wire ms | Ratio | Rounds slower | Second v0.1.8 copy, ratio |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.59 | 0.65 | **1.18** | 12 | 1.00 | 0.26 | 0.21 | 0.82 | 4 | 0.94 |
| Q2: Filtered count | 2.81 | 2.89 | **1.05** | 13 | 1.00 | 2.18 | 2.34 | **1.06** | 13 | 1.07 |
| Q3: Group by status | 11.09 | 10.92 | 0.99 | 5 | 1.01 | 10.32 | 10.06 | 0.97 | 5 | 1.00 |
| Q4: Region × status breakdown | 15.96 | 15.82 | 0.99 | 6 | 0.98 | 14.87 | 14.62 | 0.98 | 2 | 1.00 |
| Q5: Monthly revenue (2023) | 15.54 | 15.77 | 1.00 | 8 | 1.01 | 14.61 | 14.57 | 1.00 | 7 | 1.02 |
| Q6: Top 10 spenders | 22.98 | 21.82 | 0.96 | 6 | 0.97 | 21.90 | 22.46 | **1.03** | 9 | 0.97 |
| Q7: Regional analytics | 47.70 | 48.77 | 1.01 | 11 | 1.03 | 46.28 | 45.72 | 0.98 | 6 | 1.03 |
| Q8: Join users + orders | 19.29 | 19.29 | 1.01 | 11 | 1.01 | 17.59 | 18.27 | **1.06** | 10 | 1.02 |

**Q1 over HTTP is slower in 0.1.9 by the rule in the second run**: 1.18, slower
in 12 of 16 rounds, 0.65 against 0.59 ms, while the second copy of the
baseline reads 1.00. In the first run it reads 1.07, also in 12 rounds, which
is below the limit. Over the wire protocol it is not slower. The Q05 study
finds the same on its host, in one of two runs, and ties it to how the
harness spells `COUNT(*)`.

**No other query is slower by the rule, over HTTP or on the wire, in either
run.** These are not settled by this study: Q2 over HTTP, which reads 1.03 and
1.05, about 0.1 ms, and does repeat; and in the second run on the wire Q2
(1.06, where the second copy of the baseline reads 1.07), Q6 (1.03) and Q8
(1.06), which in the first run lie just below 1.03. Bold in the tables marks
ratios of 1.03 and more before rounding.

At 16 clients on the mixed Q2–Q8 workload, three runs of ten seconds per
server, `v0.1.8` completed 265, 223 and 273 queries per second in the first run
and 282, 269 and 266 in the second; 0.1.9 281, 247 and 273, then 275, 267 and
259; the second copy of `v0.1.8` 271, 258 and 251, then 262, 274 and 267. There
were no errors. A follow-up on the servers of the second run measured that
workload alone, ten seconds a block, six rounds, the order reversed every
round. Medians of the six rounds:

| Clients | v0.1.8 queries/s | 0.1.9 queries/s | Second v0.1.8 copy | v0.1.8 p95 ms | 0.1.9 p95 ms | Second copy p95 ms | 0.1.9 / v0.1.8, by round | Rounds lower |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 43.2 | 45.4 | 46.5 | 53.2 | 51.8 | 50.2 | 0.99 | 4 of 6 |
| 8 | 131.9 | 127.0 | 135.0 | 138.7 | 146.2 | 134.1 | 0.95 | 5 of 6 |
| 16 | 247.8 | 236.7 | 254.4 | 152.3 | 164.6 | 150.6 | 0.93 | 5 of 6 |

At 8 and 16 clients 0.1.9 completes 5% and 7% fewer, more than the two copies
of one build differ there (1%). The blocks at 16 clients above do not show it:
0.1.9 averages 6% more than the first copy after the first run and 2% less
after the second. The difference is **not settled**.

Raw samples in the order they were taken:
[first run](storage-scan-qualification/rel-0.1.9-alternating-1.jsonl),
[second run](storage-scan-qualification/rel-0.1.9-alternating-2.jsonl),
[mixed workload](storage-scan-qualification/rel-0.1.9-mixed.jsonl).

### Canonical eight-query benchmark

`bun run benchmark/run.ts` was not run on this host: it needs MySQL's own
times from the host it runs on, which take about an hour to measure. The four
runs here are those of the Q05 requalification, made on its host in two
pairs: baseline, candidate; and later candidate, baseline. In all of them
each engine container was limited to 8 CPUs and 8 GiB, Pintail's query
ceiling was 4 GiB, and each query ran two warmups followed by 15 measured
iterations. All four gates passed with answers equal to MySQL's, and both
engines reported zero concurrency errors at every client count. The four runs
reused one MySQL reference through the harness's dirty-tree override; that
file was the only difference to their commits. It was measured on that host
while other work was running, so the reports' MySQL times, and every ratio
against MySQL in them, are not a fair measurement. Only its answers count.

Memo-disabled engine track, 15 samples per arm. ClickHouse's column is the
same comparison for an engine whose image, data and settings did not change.

First pair, baseline first:

| Query | v0.1.8 median ms | 0.1.9 median ms | Change | v0.1.8 wire median ms | 0.1.9 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.55 | 0.80 | +45.5% | 0.25 | 0.46 | +84.0% | +5.8% | 197 / 196 |
| Q2: Filtered count | 2.38 | 2.84 | +19.3% | 1.82 | 2.58 | +41.8% | +9.4% | 197 / 196 |
| Q3: Group by status | 8.92 | 9.12 | +2.2% | 7.72 | 8.35 | +8.2% | +11.2% | 197 / 196 |
| Q4: Region × status breakdown | 10.73 | 11.12 | +3.6% | 11.16 | 10.89 | −2.4% | +5.2% | 197 / 196 |
| Q5: Monthly revenue (2023) | 7.86 | 8.78 | +11.7% | 7.70 | 8.79 | +14.2% | −4.9% | 197 / 196 |
| Q6: Top 10 spenders | 19.16 | 15.97 | −16.6% | 17.07 | 16.18 | −5.2% | −1.8% | 196 / 195 |
| Q7: Regional analytics | 29.80 | 28.03 | −5.9% | 28.62 | 26.70 | −6.7% | +2.0% | 196 / 195 |
| Q8: Join users + orders | 17.03 | 14.93 | −12.3% | 14.80 | 14.32 | −3.2% | +6.7% | 196 / 195 |

Second pair, candidate first:

| Query | v0.1.8 median ms | 0.1.9 median ms | Change | v0.1.8 wire median ms | 0.1.9 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.62 | 0.66 | +6.5% | 0.30 | 0.31 | +3.3% | +20.5% | 197 / 197 |
| Q2: Filtered count | 2.38 | 2.26 | −5.0% | 1.78 | 2.21 | +24.2% | +13.7% | 197 / 197 |
| Q3: Group by status | 8.25 | 9.29 | +12.6% | 7.68 | 8.51 | +10.8% | −1.8% | 197 / 197 |
| Q4: Region × status breakdown | 11.08 | 14.66 | +32.3% | 16.94 | 16.10 | −5.0% | +8.8% | 197 / 197 |
| Q5: Monthly revenue (2023) | 8.96 | 9.26 | +3.4% | 7.98 | 8.21 | +2.9% | +10.2% | 197 / 197 |
| Q6: Top 10 spenders | 19.66 | 19.61 | −0.2% | 19.74 | 19.76 | +0.1% | −1.8% | 197 / 196 |
| Q7: Regional analytics | 26.44 | 29.90 | +13.1% | 25.89 | 30.83 | +19.1% | +22.3% | 196 / 196 |
| Q8: Join users + orders | 13.46 | 14.59 | +8.4% | 12.39 | 14.00 | +13.0% | −1.0% | 196 / 196 |

Q1, Q3, Q4 and Q5 read slower over HTTP in both pairs, but in one of the two
by only 2% to 7%. Side by side on this study's host Q3,
Q4 and Q5 read between 0.95 and 1.01, and ClickHouse, which did not change,
moves by up to 22% within a pair. These pairs show no change on those three
and could not have shown a small one. The mixed workload at 16 clients reads
289 and 356 queries per second for `v0.1.8` against 276 and 333 for 0.1.9.

`COUNT(*)` alone completes 9% to 26% fewer queries per second in 0.1.9 as the harness spells it; the [Q05 study](q05-join-qualification.md) follows that up.

The raw reports, in the order they ran, are
[baseline](storage-scan-qualification/rel-0.1.9-eight-query-baseline.json),
[candidate](storage-scan-qualification/rel-0.1.9-eight-query-candidate.json),
[candidate repeat](storage-scan-qualification/rel-0.1.9-eight-query-candidate-repeat.json)
and [baseline repeat](storage-scan-qualification/rel-0.1.9-eight-query-baseline-repeat.json).
The harness PASS covers exact answers and its memo-dashboard speed threshold.
It is not a cross-revision regression gate.

### Release gate

The release gate produced the correctness evidence separately; it was not
re-run here. On the candidate commit itself its fixed MySQL oracle corpus
passed (4,504 cases against MySQL 8.4.13), and its E2E ledgers record 8,480
checks passed with 0 failed, 3 documented-gap warnings and 49 skipped on
both MySQL 8.4 and 8.0. The whole gate passed on it, 21 of 21
stages.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- The two harness 20M pairs were made on the Q05 study's host, not on this
  one. The alternating measurement, made twice here, takes their place on
  this host.
- The alternating measurement's third server is a second copy of the
  baseline. In the 0.1.8 study it was the candidate kept from merging.
- The alternating measurement was not repeated after a long idle time.
- Both arms also read the previous study's format-7 fixture.
- An interleaved repeat of the store scan probe was added, because one case
  was slower in both rounds, and a follow-up of the mixed workload.

## Historical: 0.1.8 release requalification (superseded)

This section records the requalification for the 0.1.8 release, before the
0.1.9 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.8 stable release. The baseline is the
previous stable release, tag `v0.1.7` (tag object
`b3a7784dc74ef21ce247f01a657e3cf48439db0b`, commit
`8ba6ac0808cc48e6377876ad12332ae6f12044fb`). The candidate is the 0.1.8
release tree (`2c8539d939ead1fa6fea29b85a0f225125243bc8`). Both releases
contain this change, so the pair measures what every other engine change
between the two releases did to it. That includes segment format 8, which
0.1.8 writes and `v0.1.7` cannot read.

**These numbers are not comparable with the tables of the earlier studies
below.** The probes and the TPC-H passes ran on one 16-vCPU cloud host (AMD
EPYC, 31 GiB of RAM, `/dev/kvm` present) with a local docker daemon. The
0.1.7 study's host was an AMD Ryzen 9 9950X, a faster processor; none was
available for this one. The 20M measurements ran on this host too. Pintail
and the probes ran natively; the harness MySQL, and in the 20M measurements
every engine, ran in containers. Compare the two arms only within each
table.

The executables are release builds from clean detached checkouts, built on
this host, each with its own target directory and its own tree's pinned
compiler (Rust 1.97.0 for the baseline, 1.99.0 for the candidate), so a
compiler change is part of what the probes and the TPC-H passes compare.
Pintail digests are `2baa0d79…` (baseline) and `b26c8410…` (candidate); the
probe digests are in the [JSON](storage-scan-qualification.json). They are
not the builds of the
[Q05 requalification](q05-join-qualification.md),
which ran on its own host. The measurements ran strictly one after another,
after every build and all seeding of the probe fixtures had ended. The
host's own management agents ran beside them, at most about one third of one
logical CPU during the probes and about one during the TPC-H passes
([load samples](storage-scan-qualification/rel-0.1.8-host-load.json), one
every 15 seconds).

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.7` probe and then opened by both
executables, baseline first. Both checked every returned value, and its
order, against independently generated expected rows, including a check that
no trailing rows were missing. The four answer files match byte for byte
(`cmp`), and their SHA-256 digests are identical to those of the original
study and of every requalification since.

The fixture has the shape described in the 0.1.5 section: 39 segments of at
most 524,288 rows, a partial final segment, and 1,501,693,860 bytes in its
directory including the manifest and WAL. `v0.1.7` wrote it in segment
format 7; it is exactly as large as the format-7 copy of the 0.1.7 study.
Neither executable changed it: the SHA-256 digest of every file, the
manifest's included, is the same before and after both probes
([listing](storage-scan-qualification/rel-0.1.8-fixture-files.txt)). The
probes open the table directly and start no background merge, so nothing was
rewritten into format 8 and the candidate read the format-7 segments as they
were. A server does merge, and what it writes the older release cannot read,
so the TPC-H and 20M runs gave each arm a replica of its own.

| Selection / projection | Returned rows | v0.1.7 decoded | 0.1.8 decoded | v0.1.7 pruned | 0.1.8 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,221 | 1,221 | 3,648 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,452 | 1,452 | 18,024 | 18,024 |
| Null predicate, reordered mixed output | 822,359 | 4,884 | 4,884 | 14,592 | 14,592 |
| No matches | 0 | 1,221 | 1,221 | 18,255 | 18,255 |

Both arms report the same counters, and they are the ones the 0.1.7 study
measured for 0.1.7. Raw output:
[baseline](storage-scan-qualification/rel-0.1.8-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.8-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.8-adversarial-answers.sha256).
Both arms used the example sources in their own trees, which are identical
between the two releases.

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.7` probe seeded (20
segments, format 7, 86,117,771 bytes, unchanged after both rounds). Each
probe runs two warmups and seven measured iterations, with SQL
settled-result memoization disabled, and checks every expected result. This
is warm-cache evidence. Two rounds ran, and in each all baseline probes ran
before any candidate probe. The table is the second round, as in the 0.1.7
study:

| Probe | Case | v0.1.7 median ms | 0.1.8 median ms | v0.1.7 min ms | 0.1.8 min ms | Speedup | First round's speedup | Decoded blocks, both arms |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| scan | narrow-last | 14.893 | 14.940 | 14.457 | 14.646 | 1.00× | 1.04× | 1,221 |
| scan | wide | 1,079.145 | 292.129 | 1,052.834 | 282.318 | 3.69× | 2.84× | 29,304 |
| scan | text-all | 14.067 | 9.773 | 13.887 | 9.650 | 1.44× | 1.08× | 1,221 |
| scan | text-selective | 14.074 | 10.588 | 13.832 | 9.696 | 1.33× | 1.25× | 1,221 |
| scan | mixed-selective | 83.845 | 80.567 | 81.871 | 77.622 | 1.04× | **0.90×** | 2,442 |
| query | numeric-filter | 3.241 | 2.856 | 3.189 | 2.675 | 1.13× | 1.02× | — |
| query | text-filter | 2.592 | 1.870 | 2.401 | 1.732 | 1.39× | 1.33× | — |
| query | text-all | 3.109 | 2.204 | 2.921 | 2.142 | 1.41× | 1.29× | — |
| query | wide-expression | 11,123.254 | 11,454.327 | 10,965.588 | 11,108.294 | **0.97×** | **0.97×** | — |

Every result value is identical in both arms, and so is every decoded-block
count. The wide scan is 2.8–3.7× faster, the dense text scans 1.1–1.4×, and
the two text counts 1.3–1.4×; narrow-last does not change. Two cases are
not faster:

- **wide-expression** is 3.0% slower on the median and 1.3% on the minimum,
  and 2.8% and 1.2% in the first round. The two rounds of one unchanged
  build differ by about 12% on this case, so this pair cannot tell a small
  slowdown from noise.
- **mixed-selective** was 11% slower on the median and 5% on the minimum in
  the first round (90.673 against 81.500 ms), and 4% faster on the median
  and 5% on the minimum in the second. The rounds disagree on the direction,
  so no change is claimed.

This study did not attribute any difference to a commit. Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.8-uniform-scan-baseline-repeat.txt),
[scan candidate](storage-scan-qualification/rel-0.1.8-uniform-scan-candidate-repeat.txt),
[query baseline](storage-scan-qualification/rel-0.1.8-uniform-query-baseline-repeat.txt),
[query candidate](storage-scan-qualification/rel-0.1.8-uniform-query-candidate-repeat.txt);
first round without the `-repeat` suffix.

The probes did not read format 8. The candidate read format 8 only in the
TPC-H and 20M runs below, from the replicas it wrote itself.

### TPC-H SF1

The two binaries alternated for three passes each, baseline first. Every
pass loaded a fresh replica of 8,660,779 rows across eight tables (6,000,749
line items). Each of the four supported queries ran once per replica, in a
fixed order, with settled-result memoization disabled. All **24 comparisons
were byte-exact against MySQL 8.4.11**. This is the repository's four-query
workload, not the full 22-query suite. Both arms used a 16 GiB per-query and
32 GiB process spill allowance and a 4 GiB query-memory ceiling.

Both binaries ran under one harness, the candidate tree's. 0.1.8 changed the
seeder: it now inserts over several connections and builds the secondary
indexes after the load. The rows are the same; the per-table counts equal
the 0.1.7 study's. A watcher outside the repository raised the harness
MySQL's buffer pool to 4 GiB in every pass as soon as the final server
answered over TCP, while it counted no line-item rows, and read it back at
4 GiB about 25 seconds later, before the queries
([watcher log](storage-scan-qualification/rel-0.1.8-tpch-buffer-pool.txt)).

| Query | v0.1.7 median ms | 0.1.8 median ms | Speedup | v0.1.7 samples ms | 0.1.8 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 3,934 | 309 | 12.73× | 4,064 / 3,934 / 3,716 | 316 / 309 / 117 |
| q03-shipping-priority | 99 | 83 | 1.19× | 99 / 174 / 94 | 144 / 83 / 68 |
| q05-local-supplier-volume | 202 | 184 | 1.10× | 199 / 213 / 202 | 291 / 157 / 184 |
| q10-returned-item-reporting | 276 | 251 | 1.10× | 391 / 276 / 241 | 273 / 203 / 251 |

q01 is faster by an order of magnitude in every pass. The three join queries
have a lower median in the candidate, but their samples overlap: the
slowest q05 sample, 291 ms, is the candidate's. With one sample per pass
this study claims no change for them. Raw pass reports are
`storage-scan-qualification/rel-0.1.8-tpch-{baseline,candidate}-{1,2,3}.json`.
The command is the one in the 0.1.5 section below.

### Canonical eight-query benchmark

`bun run benchmark/run.ts` ran four times on this host, in two pairs: the
candidate, then the baseline; and later the baseline, then the candidate.
**The two pairs contradict each other**, so a third measurement, the
alternating one below, compares the builds side by side. The
[Q05 requalification](q05-join-qualification.md) uses
the same runs. In all of them each engine container was limited to 8 CPUs
and 8 GiB, Pintail's query ceiling was 4 GiB, and each query ran two warmups
followed by 15 measured iterations.

The first candidate run is the release gate's own bench run on the candidate
commit, and it is the run whose figures the release banks as its benchmark.
It measured MySQL's times and answers on this host. The other three runs
reused them, over the same seeded data, through the harness's dirty-tree
override; that reference file was the only difference to their commits. Each
arm ran its own tree's harness and its own Dockerfile with its defaults: the
candidate's image holds a profile-guided build, the baseline's a plain one.
All four gates passed with exact answers, and both engines reported zero
concurrency errors at every client count.

Memo-disabled engine track, 15 samples per arm. ClickHouse's column is the
same comparison for an engine whose image, data and settings did not change.
The last column counts the fact table's segments in each arm.

First pair, candidate first:

| Query | v0.1.7 median ms | 0.1.8 median ms | Change | v0.1.7 min ms | 0.1.8 min ms | v0.1.7 wire median ms | 0.1.8 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.74 | 0.86 | **+16.2%** | 0.66 | 0.56 | 0.43 | 0.47 | +9.3% | +73.0% | 190 / 107 |
| Q2: Filtered count | 4.28 | 3.36 | −21.5% | 3.54 | 2.71 | 3.52 | 2.72 | −22.7% | +30.2% | 190 / 107 |
| Q3: Group by status | 11.44 | 13.20 | **+15.4%** | 10.15 | 11.76 | 10.24 | 14.47 | **+41.3%** | +22.1% | 190 / 107 |
| Q4: Region × status breakdown | 15.41 | 35.48 | **+130.2%** | 13.60 | 19.57 | 15.69 | 15.96 | +1.7% | +50.7% | 188 / 107 |
| Q5: Monthly revenue (2023) | 12.24 | 16.48 | **+34.6%** | 11.28 | 14.41 | 11.06 | 16.63 | **+50.4%** | +44.9% | 188 / 107 |
| Q6: Top 10 spenders | 20.97 | 37.70 | **+79.8%** | 19.81 | 23.06 | 21.10 | 28.66 | **+35.8%** | +17.0% | 186 / 107 |
| Q7: Regional analytics | 37.06 | 58.97 | **+59.1%** | 35.04 | 47.52 | 37.39 | 51.04 | **+36.5%** | +44.2% | 186 / 107 |
| Q8: Join users + orders | 20.14 | 19.28 | −4.3% | 17.87 | 16.58 | 19.30 | 20.86 | +8.1% | +15.3% | 184 / 107 |

Second pair, baseline first:

| Query | v0.1.7 median ms | 0.1.8 median ms | Change | v0.1.7 min ms | 0.1.8 min ms | v0.1.7 wire median ms | 0.1.8 wire median ms | Wire change | ClickHouse's change | Segments |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.02 | 0.47 | −53.9% | 0.86 | 0.42 | 0.27 | 0.24 | −11.1% | +6.0% | 190 / 197 |
| Q2: Filtered count | 4.09 | 2.01 | −50.9% | 3.91 | 1.92 | 3.55 | 1.72 | −51.5% | −17.1% | 190 / 197 |
| Q3: Group by status | 11.22 | 8.96 | −20.1% | 10.45 | 8.39 | 10.09 | 8.39 | −16.9% | +2.8% | 190 / 197 |
| Q4: Region × status breakdown | 15.10 | 13.04 | −13.6% | 13.27 | 10.99 | 15.02 | 12.57 | −16.3% | +7.9% | 188 / 197 |
| Q5: Monthly revenue (2023) | 12.26 | 9.45 | −22.9% | 11.71 | 8.43 | 11.69 | 8.34 | −28.7% | −0.3% | 188 / 197 |
| Q6: Top 10 spenders | 26.04 | 18.17 | −30.2% | 23.12 | 16.96 | 20.52 | 18.60 | −9.4% | +3.0% | 186 / 197 |
| Q7: Regional analytics | 37.98 | 29.88 | −21.3% | 36.60 | 28.30 | 36.31 | 27.69 | −23.7% | +2.7% | 186 / 196 |
| Q8: Join users + orders | 19.83 | 16.78 | −15.4% | 17.65 | 15.84 | 18.46 | 16.54 | −10.4% | −3.4% | 184 / 196 |

**In the first pair 0.1.8 is slower on six of the eight queries over HTTP, by
15% to 130%. In the second it is faster on all eight.** The baseline's two
runs agree within 6% except on Q1 and on Q6 over HTTP; the candidate's do
not agree with each other. Two things differed between the candidate's runs:

- ClickHouse was 15% to 73% slower on every query in the first candidate
  run, so the host was slower then. That does not explain all of it: Q6
  slowed by far more than ClickHouse did, and the minima of Q3 to Q7 are
  higher too.
- The first candidate run waited 25 minutes for MySQL's cold Q6, and in that
  time the server merged its fact table from 188 segments to 107. The second
  reused MySQL's times, ended in six minutes and never got there.

**The cause of the slow first candidate run was not found.** The alternating
measurement shows that the merged layout alone does not bring it about.

At 16 clients on the mixed Q2–Q8 workload Pintail completed 251.6 and 202.9
queries per second in the baseline runs and 232.6 and 256.9 in the candidate
runs. On the memo track, where a repeated query is answered from the settled
memo, Q6 falls from 9.45 and 8.99 ms to 1.34 and 1.01 ms. The raw reports,
in the order they ran, are
[candidate](storage-scan-qualification/rel-0.1.8-eight-query-candidate.json),
[baseline](storage-scan-qualification/rel-0.1.8-eight-query-baseline.json),
[baseline repeat](storage-scan-qualification/rel-0.1.8-eight-query-baseline-repeat.json)
and [candidate repeat](storage-scan-qualification/rel-0.1.8-eight-query-candidate-repeat.json).
The harness PASS covers exact answers and its memo-dashboard speed
threshold. It is not a cross-revision regression gate.

### Both builds side by side, alternating

A server left alone merges the segments a copy leaves behind, and it stays in
the merged state. All four runs above caught the baseline in the middle of
that. This measurement compares the builds after it.

The same two images were loaded side by side on this host, each server with a
replica it had copied itself from one MySQL, with the limits above and the
memo disabled. Each query ran two warmups and 15 samples over HTTP, then the
same over the MySQL wire protocol, on one build and then on the next. The
order was reversed every round, for 16 rounds. ClickHouse ran one query per
round as a control for the machine. A third server, the candidate's image set
to keep its copied segments apart (`PINTAIL_COMPACTION_INPUT_ROWS=1`,
`PINTAIL_COMPACTION_OUTPUT_ROWS=50000`), shows what the merged layout costs.
Before the first round every query's answer was equal in all three servers;
the comparison with MySQL is the one in the four runs above.

The rule was fixed before any figure was seen: in each round the ratio of the
two builds' medians is taken, and 0.1.8 counts as slower on a query when the
median of the 16 ratios is above 1.10 and at least 12 rounds point that way.

Phase A began once no segment count had changed for a minute. After the
copies, `v0.1.7` had merged its fact table down to 74 segments within about
six minutes and 0.1.8 to 107 within about nine; the third server kept 200.
No count changed during the rounds, and CPU steal was at most 0.5%.

| Query | v0.1.7 HTTP ms | 0.1.8 HTTP ms | Ratio | Rounds slower | v0.1.7 wire ms | 0.1.8 wire ms | Ratio | Rounds slower | 0.1.8 merged against unmerged, HTTP | Wire |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.42 | 0.41 | 0.99 | 7 | 0.15 | 0.16 | 0.99 | 8 | 0.83 | 0.71 |
| Q2: Filtered count | 3.57 | 2.06 | 0.58 | 0 | 3.14 | 1.63 | 0.51 | 0 | 1.05 | 1.02 |
| Q3: Group by status | 10.10 | 8.16 | 0.80 | 1 | 9.39 | 7.43 | 0.79 | 0 | 1.09 | 1.08 |
| Q4: Region × status breakdown | 14.06 | 11.55 | 0.82 | 0 | 12.80 | 10.78 | 0.84 | 0 | 1.06 | 1.07 |
| Q5: Monthly revenue (2023) | 13.60 | 11.05 | 0.81 | 1 | 12.94 | 10.37 | 0.79 | 0 | **1.52** | **1.54** |
| Q6: Top 10 spenders | 19.62 | 16.21 | 0.82 | 0 | 19.28 | 15.86 | 0.82 | 0 | 1.05 | 1.05 |
| Q7: Regional analytics | 36.30 | 32.69 | 0.89 | 0 | 35.57 | 32.19 | 0.91 | 1 | **1.25** | **1.26** |
| Q8: Join users + orders | 18.10 | 15.06 | 0.83 | 0 | 17.21 | 14.38 | 0.84 | 0 | 1.08 | 1.06 |

Phase B ran the same 16 rounds after all three servers had been left alone
for 38 minutes. No segment count had changed in that time, and none changed
during the rounds. The disk-read counter of each server's process did not
move in any warmup or sample. CPU steal was at most 1.7% in one block. A
first start of phase B took no figure: its wire connections had been opened
before the idle time and were closed when the first wire query came. The
rounds then ran over new connections on the untouched replicas.

| Query | v0.1.7 HTTP ms | 0.1.8 HTTP ms | Ratio | Rounds slower | v0.1.7 wire ms | 0.1.8 wire ms | Ratio | Rounds slower | 0.1.8 merged against unmerged, HTTP | Wire |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 0.64 | 0.59 | 0.93 | 7 | 0.24 | 0.23 | 0.97 | 7 | 0.83 | 0.71 |
| Q2: Filtered count | 3.92 | 2.37 | 0.60 | 0 | 3.41 | 1.88 | 0.56 | 0 | 1.06 | 1.06 |
| Q3: Group by status | 11.78 | 9.57 | 0.83 | 0 | 10.76 | 8.70 | 0.82 | 0 | 1.07 | 1.07 |
| Q4: Region × status breakdown | 15.40 | 13.00 | 0.85 | 1 | 14.52 | 12.14 | 0.84 | 0 | 1.08 | 1.06 |
| Q5: Monthly revenue (2023) | 15.31 | 12.56 | 0.82 | 0 | 14.30 | 11.90 | 0.81 | 0 | **1.49** | **1.52** |
| Q6: Top 10 spenders | 25.01 | 21.36 | 0.92 | 1 | 22.30 | 18.16 | 0.80 | 0 | 0.99 | 1.02 |
| Q7: Regional analytics | 44.01 | 36.62 | 0.81 | 0 | 45.05 | 36.34 | 0.80 | 0 | **1.34** | **1.35** |
| Q8: Join users + orders | 21.45 | 19.00 | 0.88 | 1 | 19.10 | 16.17 | 0.86 | 0 | 1.04 | 1.05 |

**By the rule 0.1.8 is slower on no query, over HTTP or on the wire, in
either phase.** Q1 does not change; Q2 to Q8 take 8% to 49% less time. At 16
clients on the mixed Q2–Q8 workload, three runs of ten seconds per server,
`v0.1.7` completed 293, 305 and 316 queries per second in phase A and 266,
273 and 261 in phase B, and 0.1.8 300, 341 and 336, then 263, 291 and 279,
with no errors. Raw samples in the order they were taken:
[phase A](storage-scan-qualification/rel-0.1.8-alternating-a.jsonl),
[phase B](storage-scan-qualification/rel-0.1.8-alternating-b.jsonl).

**The merged layout has a cost of its own.** The same 0.1.8 build takes about
1.5 times as long on Q5, and 1.25 to 1.35 times as long on Q7, from its
merged segments as from the unmerged ones. Against `v0.1.7`, which merges
too, 0.1.8 is still faster on both. The reason was not established here.

### Release gate

The release gate banked the correctness evidence separately; it was not
re-run here. On the candidate commit itself its fixed MySQL oracle corpus
passed (4,500 cases against MySQL 8.4.13), and its E2E ledgers record 8,479
checks passed with 0 failed, 4 documented-gap warnings and 49 skipped on
both MySQL 8.4 and 8.0.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- The host is an AMD EPYC cloud host, not the Ryzen 9 9950X of the 0.1.7
  study.
- The two trees pin different compilers, and each arm used its own.
- Both TPC-H arms ran the candidate tree's harness, where the 0.1.7 study
  used each tree's own (identical then).
- The four 20M runs, shared with the Q05 study, ran candidate, baseline,
  baseline, candidate. An earlier baseline run was stopped during its memo
  track and is not used.
- Three of the four 20M runs reused the MySQL reference the first one had
  measured on the same host.
- An alternating side-by-side measurement was added, because the two 20M
  pairs contradicted each other.
- In every 20M measurement the candidate's image is profile-guided and the
  baseline's is not, because each tree's Dockerfile builds it that way.
- No format supplement: reading format 8 was not compared with reading
  format 7.

## Historical: 0.1.7 release requalification (superseded)

This section records the requalification for the 0.1.7 release, before the
0.1.8 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.7 stable release. The baseline is the
previous stable release, tag `v0.1.6` (tag object
`2e0939feec665b49ad3bdf0714916a1b0e63adb1`, commit
`596a934c5bfef63de4acad1e46806e152e79ecca`). The candidate is the 0.1.7
release tree (`938dd95a1d0f8f7ae56775e098fea8950c372f97`). Both releases
contain this change, so the pair measures what every other engine change
between the two releases did to it. That includes the 0.1.7 storage work:
segment format 7 (narrower dictionary indexes, no null bitmap for a block
without NULLs), positioned block reads behind one block cache, vector
decoding kernels, and a filter column that is also projected now being
decoded once.

**These numbers are not comparable with the 0.1.6 tables below**, which came
from 8-vCPU hosts. Every workload here ran on one 16-vCPU cloud host (AMD
Ryzen 9 9950X, 31 GiB of RAM, `/dev/kvm` present, so not a fallback VM) with
a local docker daemon, one workload after another: the probes, then the
TPC-H passes, then the 20M pair, then the format-7 supplement and the probe
repeat. Pintail and the probes ran natively; the harness MySQL, and in the
20M pair every engine, ran in containers. Compare the two arms only within
each table.

The executables are release builds from clean detached checkouts, built on
this host, each with its own target directory. Pintail digests are
`32438504…` (baseline) and `4d977aae…` (candidate); the probe digests are in
the [JSON](storage-scan-qualification.json). They are not the builds of the
[Q05 requalification](q05-join-qualification.md#historical-017-release-requalification-superseded),
which ran on its own host. No other work of this study ran during a
measurement. The host did not start idle: it was still streaming its
restored disk in while the first probes ran, and its own management agents
kept between one and four logical CPUs busy at times during the baseline
adversarial and scan probes. The uniform probes were therefore repeated on
the quiet host at the end, both arms again; the repeat is the table of
record. The whole-host [load samples](storage-scan-qualification/rel-0.1.7-host-load.json),
taken every 15 seconds, show both periods. A first TPC-H attempt failed
before measuring anything because the docker daemon still wrote through the
retired disk mount; the daemon was restarted and the pass started again.

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.6` probe and then opened by both
executables, baseline first. Both checked every returned value, and its
order, against independently generated expected rows, including a check that
no trailing rows were missing. The four answer files match byte for byte
(`cmp`), and their SHA-256 digests are identical to the original study's,
0.1.5's and 0.1.6's.

The fixture has the shape described in the 0.1.5 section: 39 segments of at
most 524,288 rows, a partial final segment, and 1,511,607,179 bytes in its
directory including the manifest and WAL. That is 2,439,848 bytes more than
the 0.1.6 study's copy, which `v0.1.5` seeded in segment format 4; `v0.1.6`
writes format 6, which adds the persisted side-index postings. Opening it
with the candidate changed nothing on disk: the file list and every file
size, the manifest's included, are identical before and after
([listing](storage-scan-qualification/rel-0.1.7-fixture-files.txt)), and the
baseline's repeat probes later read the uniform fixture again after the
candidate had opened it. The storage probes open the table directly and
start no background merge, so no segment was rewritten into format 7; the
candidate read the format-6 segments as they were. (A server is different:
the Q05 study saw the candidate merge a baseline-built replica into format 7
after start. The TPC-H and 20M runs here gave each arm its own replica.)

| Selection / projection | Returned rows | v0.1.6 decoded | 0.1.7 decoded | v0.1.6 pruned | 0.1.7 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,221 | 1,221 | 3,648 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,529 | **1,452** | 22,816 | **18,024** |
| Null predicate, reordered mixed output | 822,359 | 6,105 | **4,884** | 18,240 | **14,592** |
| No matches | 0 | 1,221 | 1,221 | 23,124 | **18,255** |

The baseline reports exactly the counters of every earlier study. The
candidate's differ in the three cases whose output also contains the
predicate column, and that is the intended effect of a 0.1.7 change: a
filter column that is also projected is now taken from the predicate fetch,
compacted to the kept rows, instead of being decoded a second time. In the
clustered case the 77 output blocks of that column are no longer decoded
(1,529 − 77 = 1,452); in the null-predicate case all 1,221 of them are not
(6,105 − 1,221 = 4,884). The pruned counter no longer counts that column's
exclusions either, which removes 4,792, 3,648 and 4,869 from the three cases.
The answers do not change. Raw output:
[baseline](storage-scan-qualification/rel-0.1.7-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.7-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.7-adversarial-answers.sha256).
Both arms used the example sources in their own trees, which are identical
between the two releases.

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.6` probe seeded (20
segments, format 6). Each probe runs two warmups and seven measured
iterations, with SQL settled-result memoization disabled, and checks every
expected result. This is warm-cache evidence. In each round all baseline
probes ran before any candidate probe. The table is the repeat on the quiet
host:

| Probe | Case | v0.1.6 median ms | 0.1.7 median ms | v0.1.6 min ms | 0.1.7 min ms | Speedup | Decoded blocks, v0.1.6 → 0.1.7 |
|---|---|---:|---:|---:|---:|---:|---:|
| scan | narrow-last | 37.873 | 11.255 | 37.808 | 11.192 | 3.37× | 1,221 → 1,221 |
| scan | wide | 1,343.769 | 698.305 | 1,332.461 | 694.542 | 1.92× | 29,304 → 29,304 |
| scan | text-all | 23.136 | 10.166 | 23.007 | 9.968 | 2.28× | 1,221 → 1,221 |
| scan | text-selective | 22.963 | 10.325 | 22.920 | 10.107 | 2.22× | 1,221 → 1,221 |
| scan | mixed-selective | 119.280 | 62.896 | 118.620 | 62.473 | 1.90× | 3,663 → 2,442 |
| query | numeric-filter | 20.228 | 2.356 | 19.184 | 2.318 | 8.59× | — |
| query | text-filter | 18.346 | 1.619 | 17.747 | 1.489 | 11.33× | — |
| query | text-all | 25.000 | 1.849 | 24.781 | 1.758 | 13.52× | — |
| query | wide-expression | 12,863.205 | 8,506.138 | 12,802.667 | 8,456.330 | 1.51× | — |

Every result value is identical in both arms. The candidate is faster in
every case, on the median and the minimum. mixed-selective decodes one
column fewer for the reason given above. The dense text scans that 0.1.6
made about 23% slower are now 2.2–2.3× faster than `v0.1.6`. The three
count queries fall from about 20 ms to about 2 ms. This study did not
attribute any of it to a commit.

The first round, run while the host was still restoring its disk, agrees on
the candidate (every scan within 4% of the repeat, every query within 3%
except numeric-filter, 1.99 against 2.36 ms) but not on the baseline: its
wide scan took 1,598 ms against 1,344 ms in the repeat, narrow-last 42.8
against 37.9 ms, and text-all 25.4 against 23.1 ms. On those first-round
numbers the speedups are larger (wide 2.29×, narrow-last 3.68×) and are not
claimed. Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.7-uniform-scan-baseline-repeat.txt),
[scan candidate](storage-scan-qualification/rel-0.1.7-uniform-scan-candidate-repeat.txt),
[query baseline](storage-scan-qualification/rel-0.1.7-uniform-query-baseline-repeat.txt),
[query candidate](storage-scan-qualification/rel-0.1.7-uniform-query-candidate-repeat.txt);
first round without the `-repeat` suffix.

### Segment format 7

The fixtures above were written by `v0.1.6`, so the candidate read format 6.
A supplement had the candidate seed both fixtures itself, in format 7, and
run its own probes on them.

- **Row preservation.** The candidate-seeded adversarial fixture returns the
  same four answer files: identical SHA-256 digests, and the same counters as
  the candidate's row above. It is 1,501,693,860 bytes, 0.66% smaller than
  the format-6 copy: its bulk is 64-byte opaque payloads, which the narrower
  format does not shrink. The uniform fixture shrinks from 153,845,369 to
  86,117,771 bytes (−44.0%).
- **Downgrade.** `v0.1.6` refuses a copy of the candidate-written fixture at
  open: the candidate also writes manifest version 4, and `v0.1.6` stops
  there (`CorruptManifest … unsupported format version`), as the 0.1.7
  upgrade notes say a downgrade will. The copy was deleted afterwards.
- **Speed.** Reading format 7 is slower than reading format 6 for the wide
  projections. With the candidate binary, two runs on each fixture (format
  6: the repeat plus a further scan run, and the first round plus the repeat
  for the queries):

| Case | Format 6 median ms | Format 7 median ms | Change |
|---|---:|---:|---:|
| scan wide | 698.305 / 730.385 | 832.081 / 781.918 | **+7% to +19%** |
| scan text-all | 10.166 / 9.956 | 10.469 / 10.372 | +2% to +5% |
| scan mixed-selective | 62.896 / 62.688 | 62.946 / 63.305 | −1% to +1% |
| scan narrow-last | 11.255 / 11.893 | 11.576 / 11.611 | within noise |
| query text-all | 1.798 / 1.849 | 2.102 / 2.141 | **+14% to +19%** (about 0.3 ms) |
| query wide-expression | 8,523.288 / 8,506.138 | 9,066.196 / 9,234.082 | **+6% to +9%** |

This study did not establish why the wide decode is slower on format 7. Even on format 7 the candidate's wide scan
is 1.6–1.7× faster than `v0.1.6` on format 6, and wide arithmetic 1.39–1.42×.
Raw: `storage-scan-qualification/rel-0.1.7-format7-*`.

### TPC-H SF1

The two binaries alternated for three passes each, baseline first, each
with its own tree's harness (the harness sources are identical between the
releases). Every pass loaded a fresh replica of 8,660,779 rows across eight
tables (6,000,749 line items). Each of the four supported queries ran once
per replica, in a fixed order, with settled-result memoization disabled. All
**24 comparisons were byte-exact against MySQL 8.4.11**. This is the
repository's four-query workload, not the full 22-query suite. Both arms used
a 16 GiB per-query and 32 GiB process spill allowance and a 4 GiB
query-memory ceiling. A watcher outside the repository raised the harness
MySQL's buffer pool to 4 GiB in every pass as soon as the final server
answered over TCP, while it counted no line-item rows, and read it back at
4 GiB until the container was removed after the queries
([watcher log](storage-scan-qualification/rel-0.1.7-tpch-buffer-pool.txt)).

| Query | v0.1.6 median ms | 0.1.7 median ms | Speedup | v0.1.6 samples ms | 0.1.7 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 2,993 | 3,016 | **0.99×** | 2,950 / 3,103 / 2,993 | 3,016 / 3,366 / 2,781 |
| q03-shipping-priority | 136 | 64 | 2.13× | 131 / 153 / 136 | 75 / 64 / 62 |
| q05-local-supplier-volume | 238 | 131 | 1.82× | 215 / 291 / 238 | 148 / 131 / 115 |
| q10-returned-item-reporting | 272 | 184 | 1.48× | 244 / 289 / 272 | 184 / 187 / 155 |

q01 is unchanged: its candidate median is 0.8% above the baseline's, inside
both arms' spread (2,781–3,366 ms in the candidate), and its fastest sample
is the candidate's. The three join queries are 1.5–2.1× faster. Raw pass
reports are `storage-scan-qualification/rel-0.1.7-tpch-{baseline,candidate}-{1,2,3}.json`.
The command is the one in the 0.1.5 section below.

### Canonical eight-query benchmark

`bun run benchmark/run.ts` ran four times on this host from clean
checkouts, in the order baseline, candidate, candidate, baseline (host
fingerprint `4b800c7c…`). Each checkout was reset to its commit before each
run and left untouched during it. Each engine container was limited to 8 CPUs
and 8 GiB, Pintail's query ceiling was 4 GiB, and each query ran two warmups
followed by 15 measured iterations. Neither tree's banked MySQL reference
matched this host, so every run measured its own. All four gates passed with
exact answers, and both engines reported zero concurrency errors at every
client count. This pair is separate from the Q05 study's, which ran on
another host of the same type and measured the same direction and size.

Memo-disabled engine track, pooling both runs of each arm (30 samples each):

| Query | v0.1.6 run medians ms | 0.1.7 run medians ms | v0.1.6 pooled median | 0.1.7 pooled median | v0.1.6 pooled min | 0.1.7 pooled min | Pooled median change |
|---|---:|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.49 / 1.68 | 0.33 / 0.36 | 1.55 | 0.36 | 1.41 | 0.28 | −76.8% |
| Q2: Filtered count | 28.48 / 25.86 | 2.88 / 2.67 | 26.87 | 2.73 | 24.80 | 2.54 | −89.8% |
| Q3: Group by status | 85.60 / 86.63 | 10.37 / 11.17 | 85.73 | 10.73 | 82.37 | 9.43 | −87.5% |
| Q4: Region × status breakdown | 101.96 / 102.06 | 14.11 / 13.35 | 101.97 | 13.52 | 98.11 | 12.64 | −86.7% |
| Q5: Monthly revenue (2023) | 54.10 / 54.89 | 13.07 / 12.58 | 54.67 | 12.73 | 51.98 | 12.16 | −76.7% |
| Q6: Top 10 spenders | 279.98 / 281.51 | 21.48 / 23.35 | 280.11 | 22.55 | 268.90 | 18.99 | −92.0% |
| Q7: Regional analytics | 222.03 / 232.61 | 35.03 / 38.59 | 224.82 | 36.44 | 213.50 | 29.72 | −83.8% |
| Q8: Join users + orders | 163.16 / 161.34 | 16.24 / 15.48 | 163.09 | 16.04 | 155.23 | 14.68 | −90.2% |

**No query is slower in the candidate.** Every candidate run is faster than
every baseline run on every query, far beyond the run-to-run spread of the
same build (up to 11.3% between the two baseline runs and 9.2% between the
two candidate runs). The Q8 and Q1 regressions the 0.1.6 study reported are
gone. On the memo track every candidate pooled median is lower, by 64% to
81%. At 16 clients on the mixed Q2–Q8 workload, Pintail completed 30.2 and
30.5 queries per second in the baseline runs and 217.0 and 262.6 in the
candidate runs. The raw reports are the
[baseline](storage-scan-qualification/rel-0.1.7-eight-query-baseline.json),
[candidate](storage-scan-qualification/rel-0.1.7-eight-query-candidate.json),
[candidate repeat](storage-scan-qualification/rel-0.1.7-eight-query-candidate-repeat.json)
and [baseline repeat](storage-scan-qualification/rel-0.1.7-eight-query-baseline-repeat.json)
runs. The harness PASS covers exact answers and its memo-dashboard speed
threshold. It is not a cross-revision regression gate.

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. Its fixed MySQL oracle corpus passed at `d9c6210c` (2,586 cases against
MySQL 8.4.11), and the banked E2E ledgers record 7,061 checks passed with 0
failed, 6 documented-gap warnings and 49 skipped on both MySQL 8.4 and 8.0.
The commits after `d9c6210c` up to the candidate change no engine crate and
no benchmark harness source.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- Every workload ran on one 16-vCPU, 31 GiB cloud host with a local docker
  daemon, not on the 8-vCPU hosts of 0.1.6.
- The uniform probes ran twice; the first round's baseline was slowed by the
  host's disk restore, and the quiet repeat is the table of record.
- The candidate's counters differ from every earlier study's in three
  adversarial cases, by design of a 0.1.7 change; the answers are identical.
- A format-7 supplement was added, because 0.1.7 changes the segment format
  and the release-to-release fixture is format 6.
- The 20M pair ran baseline, candidate, candidate, baseline, every run from a
  clean checkout; none shared a MySQL reference.
- A watcher outside the repository set the TPC-H buffer pool; it was
  confirmed on every pass. One attempt that failed before measuring, on a
  docker daemon error, was discarded.

## Historical: 0.1.6 release requalification (superseded)

This section records the requalification for the 0.1.6 release, before the
0.1.7 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.6 stable release. The baseline is the
previous stable release, tag `v0.1.5` (commit
`2d328f8e2ed5681c0189607cbea424867faa869b`). The candidate is the 0.1.6
release tree (`8b343370ca9741b94d04012c88ffdd6dd330e24e`). Both releases
contain this change and the later Q05 join change, so the pair measures what
every other engine change between the two releases did to them. That
includes the 0.1.6 storage work: the segment side index, turned on by
default, and its postings persisted in the segment file.

The probes and the TPC-H passes ran on one 8-vCPU cloud host (AMD Ryzen 9
9950X, 15 GiB of RAM) with a local docker daemon; Pintail and the probes ran
natively and the harness MySQL in a container. The 20M pair ran on a second
host of the same type. **These numbers are not comparable with the 0.1.5
tables below**, which came from a 32-logical-CPU build host and a separate
docker host. Compare the two arms only within each table.

The executables are release builds from clean detached checkouts, built on
the probe host itself: Pintail digests `51a35a88…` (baseline) and `f572fbb4…`
(candidate). They are not the byte-identical builds of the
[Q05 requalification](q05-join-qualification.md#historical-016-release-requalification-superseded),
which were built on its own host from the same commits. No other work of this
study ran on the probe host while it measured. The host's own management
agents did: the whole-host
[load samples](q05-join-qualification/rel-0.1.6-host-load.json), taken every
15 seconds, show them in brief bursts. One of about two logical CPUs was
sampled during the baseline scan probe, and one of about four during the
third baseline TPC-H pass, again while the third candidate pass was seeding.
Neither arm was re-run for them.

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.5` probe and then opened by both
executables. Both checked every returned value, and its order, against
independently generated expected rows, including a check that no trailing
rows were missing. The four answer files match byte for byte (`cmp`). Their
SHA-256 digests are also identical to the original study's and to 0.1.5's.

The fixture is the one described in the 0.1.5 section: 39 segments of at most
524,288 rows, a partial final segment, and 1,509,167,331 bytes in its
directory including the manifest and WAL.

| Selection / projection | Returned rows | v0.1.5 decoded | 0.1.6 decoded | v0.1.5 pruned | 0.1.6 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,221 | 1,221 | 3,648 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,529 | 1,529 | 22,816 | 22,816 |
| Null predicate, reordered mixed output | 822,359 | 6,105 | 6,105 | 18,240 | 18,240 |
| No matches | 0 | 1,221 | 1,221 | 23,124 | 23,124 |

Both arms report exactly the counters the 0.1.5 candidate reported. Raw
output:
[baseline](storage-scan-qualification/rel-0.1.6-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.6-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.6-adversarial-answers.sha256).
Both arms used the example sources in their own trees, which are identical
between the two releases.

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.5` probe seeded (20
segments). Each probe runs two warmups and seven measured iterations, with
SQL settled-result memoization disabled, and checks every expected result.
This is warm-cache evidence. All baseline probes, the adversarial one
included, ran before any candidate probe.

| Probe | Case | v0.1.5 median ms | 0.1.6 median ms | v0.1.5 min ms | 0.1.6 min ms | Speedup | Decoded blocks |
|---|---|---:|---:|---:|---:|---:|---:|
| scan | narrow-last | 39.182 | 38.481 | 39.018 | 38.453 | 1.02× | 1,221 |
| scan | wide | 1,396.763 | 1,392.174 | 1,386.530 | 1,373.371 | 1.00× | 29,304 |
| scan | text-all | 19.274 | 23.665 | 19.231 | 23.539 | **0.81×** | 1,221 |
| scan | text-selective | 19.257 | 23.591 | 19.234 | 23.520 | **0.82×** | 1,221 |
| scan | mixed-selective | 116.881 | 125.006 | 116.640 | 123.993 | **0.94×** | 3,663 |
| query | numeric-filter | 20.741 | 23.391 | 18.699 | 21.671 | **0.89×** | — |
| query | text-filter | 19.814 | 19.842 | 18.957 | 18.847 | 1.00× | — |
| query | text-all | 28.097 | 28.275 | 25.758 | 27.299 | 0.99× | — |
| query | wide-expression | 12,953.082 | 12,072.359 | 12,594.352 | 12,030.453 | 1.07× | — |

Decoded blocks are identical in both arms. **The dense text scans
(text-all and text-selective) are about 23% slower in 0.1.6, on the median
and the minimum alike**; the seven samples in each arm are tight, so this is
not sampling noise. mixed-selective is 7% slower and the numeric-filter query
13% slower on the median (16% on the minimum). The wide scan and the other
queries are unchanged, and wide arithmetic is 7% faster. The same blocks are
decoded, so the extra time is spent per block, not on more blocks. This study
did not attribute it to a commit. Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.6-uniform-scan-baseline.txt),
[scan candidate](storage-scan-qualification/rel-0.1.6-uniform-scan-candidate.txt),
[query baseline](storage-scan-qualification/rel-0.1.6-uniform-query-baseline.txt),
[query candidate](storage-scan-qualification/rel-0.1.6-uniform-query-candidate.txt).

### TPC-H SF1

The two binaries alternated for three passes each. Every pass loaded a fresh
replica of 8,660,779 rows across eight tables (6,000,749 line items). Each of
the four supported queries ran once per replica, in a fixed order, with
settled-result memoization disabled. All **24 comparisons were byte-exact
against MySQL**. This is the repository's four-query workload, not the full
22-query suite. Both arms used a 16 GiB per-query and 32 GiB process spill
allowance and a 4 GiB query-memory ceiling. A watcher outside the repository
raised the harness MySQL's buffer pool to 4 GiB in every pass as soon as the
final server answered over TCP, while the server still counted no line-item
rows, and read it back at 4 GiB once the replica was ready, before the
queries.

| Query | v0.1.5 median ms | 0.1.6 median ms | Speedup | v0.1.5 samples ms | 0.1.6 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 3,080 | 3,020 | 1.02× | 2,994 / 3,175 / 3,080 | 3,006 / 3,020 / 3,025 |
| q03-shipping-priority | 257 | 151 | 1.70× | 238 / 265 / 257 | 156 / 143 / 151 |
| q05-local-supplier-volume | 380 | 248 | 1.53× | 380 / 388 / 373 | 271 / 230 / 248 |
| q10-returned-item-reporting | 368 | 277 | 1.33× | 355 / 368 / 374 | 308 / 269 / 277 |

A first set of six passes ran with an earlier version of the watcher, which
could not show that it had reached the final MySQL server rather than the
image's initialization server. Those passes were also exact, but they are
discarded and not banked. The table above comes from the second set. Raw pass
reports are `storage-scan-qualification/rel-0.1.6-tpch-{baseline,candidate}-{1,2,3}.json`.
The command is the one in the 0.1.5 section below.

### Canonical eight-query benchmark

This is the same paired 20M run as in the
[Q05 requalification](q05-join-qualification.md#20m-paired-comparison-2), with
the same caveats: one 8-vCPU host with a local docker daemon, and four runs
in the order baseline, first candidate (sharing the baseline's MySQL
reference through the dirty-tree override), clean candidate, baseline repeat.
Each database container was limited to 8 CPUs and 8 GiB, Pintail's query
ceiling was 4 GiB, and each query ran two warmups followed by 15 measured
iterations. All four gates passed with exact answers, and both engines
reported zero concurrency errors in every run.

Memo-disabled engine track, pooling both runs of each arm (30 samples each):

| Query | v0.1.5 pooled median ms | 0.1.6 pooled median ms | v0.1.5 pooled min ms | 0.1.6 pooled min ms | Median speedup |
|---|---:|---:|---:|---:|---:|
| Q1: Full table count | 1.83 | 2.08 | 1.47 | 1.81 | **0.88×** |
| Q2: Filtered count | 29.32 | 31.09 | 26.61 | 27.60 | 0.94× |
| Q3: Group by status | 96.20 | 98.75 | 89.68 | 89.85 | 0.97× |
| Q4: Region × status breakdown | 116.36 | 120.75 | 108.00 | 112.51 | 0.96× |
| Q5: Monthly revenue (2023) | 58.07 | 63.31 | 55.13 | 58.83 | 0.92× |
| Q6: Top 10 spenders | 298.91 | 308.45 | 285.11 | 292.39 | 0.97× |
| Q7: Regional analytics | 250.71 | 254.12 | 232.51 | 239.41 | 0.99× |
| Q8: Join users + orders | 182.34 | 213.67 | 162.11 | 183.36 | **0.85×** |

**Q8 (+17.2% pooled median, +13.1% pooled minimum) regressed between the
releases**, and every candidate run is slower than every baseline run. Q1 is
slower too (+13.6% median, +23.1% minimum), by about 0.3 ms absolute. Q5 is
slower by 9.0% on the median and 6.7% on the minimum. The remaining queries
moved less than the two baseline runs of the same build differ from each
other (up to 13.9% on a median). Taken alone, the clean pair shows every query
but Q7 10–23% slower on the median; the baseline repeat shows how much of
that one pair is this host's noise. This storage change is not established as
the cause of any of these; the pair spans the whole release. The raw reports
are in the Q05 raw directory:
[baseline](q05-join-qualification/rel-0.1.6-eight-query-baseline.json),
[candidate](q05-join-qualification/rel-0.1.6-eight-query-candidate.json),
[first candidate run](q05-join-qualification/rel-0.1.6-eight-query-candidate-shared-reference.json),
[baseline repeat](q05-join-qualification/rel-0.1.6-eight-query-baseline-repeat.json).

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. Its validation at `374d7510` passed all stages, including 1,948 oracle
cases byte-exact against MySQL 8.4 and 7,061 E2E checks with 0 failures (6
warnings, 49 skipped) on MySQL 8.4 and 8.0. Commits after `374d7510` up to the
candidate only bank evidence.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- The probes, the TPC-H passes and the 20M pair ran on 8-vCPU, 15 GiB cloud
  hosts with local docker daemons, not on the 32-logical-CPU build host and
  separate docker host of 0.1.5. The binaries here were built on the probe
  host and differ in digest from the Q05 study's builds of the same commits.
- Both arms used their own tree's probe sources; no copying was needed.
- A watcher outside the repository set the TPC-H buffer pool; it was
  confirmed on every pass. One earlier set of passes was discarded, as
  described above.
- The 20M pair was run four times rather than twice; the first candidate run
  used the dirty-tree override to share the baseline's MySQL reference.

## Historical: 0.1.5 release requalification (superseded)

This section records the requalification for the 0.1.5 release, before the
0.1.6 requalification above. Its numbers describe those revisions and hosts
only.

This evidence was re-run for the 0.1.5 stable release. The baseline is the
previous stable release, tag `v0.1.4`
(`a36e18abff0c9344a0dc14d30f159aac081b272e`). The candidate is the 0.1.5
release tree (`c7fde2b7cb2fdf473340d21c30924645a21899ec`). `v0.1.4` branched
from `a05e9e54`, which is this change's original baseline, and contains
neither this change (`2dc08de1`) nor the later Q05 join change. The pair
therefore spans both changes and every other engine change between the two
releases.

Both release executables are the same builds used in the
[Q05 requalification](q05-join-qualification.md#historical-015-release-requalification-superseded).
Pintail and the storage probes ran natively on the build host, which has 32
logical CPUs and 30 GiB of RAM. The harness MySQL and the 20M benchmark
engines ran on a separate docker host with 16 logical CPUs and 60 GiB of RAM.
**Neither host was idle.** Ten unrelated long-running containers ran on the
docker host throughout. On the build host, a server process left behind by an
earlier, unrelated validation run used close to one logical CPU (82.8% on
average in the samples where it appeared). This study did not create that
process and did not stop it. No other harness or build ran during
measurement. Whole-host
[load samples](q05-join-qualification/rel-0.1.5-host-load.json) were taken
every 15 seconds and include this study's own work.

### Row preservation: 20 million adversarial rows

The fixture was seeded once by the `v0.1.4` probe and then opened by both
executables. Both checked every returned value, and its order, against
independently generated expected rows, including a check that no trailing
rows were missing. The four answer files match byte for byte (`cmp`). Their
SHA-256 digests are also identical to the original study's.

The fixture has 39 segments. Its directory totals 1,509,167,019 bytes,
including the manifest and WAL. Each segment holds at most 524,288 rows.
Matching text is clustered in one block out of every 32, with extra matches
at scan boundaries. The predicate column has one all-null block out of every
32 and scattered nulls every 97 rows. The projected binary and variable-width
text columns have nulls every 13 and 17 rows respectively. Each non-null
binary value holds 64 deterministically generated opaque bytes. The final
segment is partial.

| Selection / projection | Returned rows | v0.1.4 decoded | 0.1.5 decoded | v0.1.4 pruned | 0.1.5 pruned |
|---|---:|---:|---:|---:|---:|
| Clustered text, predicate-only output | 632,501 | 1,298 | 1,221 | 8,440 | 3,648 |
| Clustered text, reordered mixed output | 632,501 | 1,529 | 1,529 | 22,816 | 22,816 |
| Null predicate, reordered mixed output | 822,359 | 6,105 | 6,105 | 18,240 | 18,240 |
| No matches | 0 | 1,221 | 1,221 | 23,124 | 23,124 |

The counters are identical to the original study's in both arms. In the
clustered mixed projection, the 1,529 decodes are all 1,221 predicate blocks
plus 77 blocks for each of the four output columns. So 1,144 of the 1,221
blocks in each output column are skipped, while every expected matching row
is kept. The null predicate touches every block because its nulls are
scattered.

These are the scanner's cumulative physical block counters, not counts of
distinct blocks. Pruned counts include exclusions from repeated sliced reads,
so they must not be read as a percentage of the fixture's blocks.

**Probe source.** The `v0.1.4` store API predates the range wrapper that the
current examples return. The baseline therefore used the probe sources as of
`2dc08de1`, the original probe revision, copied into the `v0.1.4` checkout
and removed after the build. The candidate used the examples in its own tree.
The only difference between the two sources is the return type of the
predicate range. The fixture, predicates, projections and checks are
identical. Raw output:
[baseline](storage-scan-qualification/rel-0.1.5-adversarial-baseline.txt),
[candidate](storage-scan-qualification/rel-0.1.5-adversarial-candidate.txt),
[answer digests](storage-scan-qualification/rel-0.1.5-adversarial-answers.sha256).

### Uniform 20-million-row probes

Both executables read the same fixture, which the `v0.1.4` probe seeded (20
segments). Each probe runs two warmups and seven measured iterations, with
SQL settled-result memoization disabled, and checks every expected result.
This is warm-cache evidence. All baseline probes ran before any candidate
probe.

| Probe | Case | v0.1.4 median ms | 0.1.5 median ms | Speedup | Decoded blocks, v0.1.4 → 0.1.5 |
|---|---|---:|---:|---:|---:|
| scan | narrow-last | 70.893 | 36.092 | 1.96× | 1,221 → 1,221 |
| scan | wide | 1,429.146 | 1,425.426 | 1.00× | 29,304 → 29,304 |
| scan | text-all | 108.359 | 18.496 | 5.86× | 2,442 → 1,221 |
| scan | text-selective | 129.164 | 17.700 | 7.30× | 2,442 → 1,221 |
| scan | mixed-selective | 201.972 | 129.725 | 1.56× | 3,663 → 3,663 |
| query | numeric-filter | 31.901 | 25.003 | 1.28× | — |
| query | text-filter | 29.588 | 24.239 | 1.22× | — |
| query | text-all | 39.076 | 34.191 | 1.14× | — |
| query | wide-expression | 18,388.322 | 14,969.474 | 1.23× | — |

The wide projected scan is unchanged. Wide arithmetic is 1.23× faster in this
release pair. That gain comes from other changes between the releases; this
storage change did not produce it (the original study measured 1.02×). The
build host is not the machine the original probes ran on, so compare absolute
times only within this table. Raw output:
[scan baseline](storage-scan-qualification/rel-0.1.5-uniform-scan-baseline.txt),
[scan candidate](storage-scan-qualification/rel-0.1.5-uniform-scan-candidate.txt),
[query baseline](storage-scan-qualification/rel-0.1.5-uniform-query-baseline.txt),
[query candidate](storage-scan-qualification/rel-0.1.5-uniform-query-candidate.txt).

### TPC-H SF1

The two binaries alternated for three passes each. Every pass loaded a fresh
replica of 8,660,779 rows across eight tables (6,000,749 line items). Each of
the four supported queries ran once per replica, in a fixed order, with
settled-result memoization disabled. All **24 comparisons were byte-exact
against MySQL**. This is the repository's four-query workload, not the full
22-query suite. Both arms used a 16 GiB per-query and 32 GiB process spill
allowance and a 4 GiB query-memory ceiling. The harness MySQL's buffer pool
was raised to 4 GiB before seeding in every pass and was confirmed before
the queries ran.

| Query | v0.1.4 median ms | 0.1.5 median ms | Speedup | v0.1.4 samples ms | 0.1.5 samples ms |
|---|---:|---:|---:|---|---|
| q01-pricing-summary | 5,213 | 3,563 | 1.46× | 5,213 / 5,245 / 5,170 | 3,541 / 3,597 / 3,563 |
| q03-shipping-priority | 3,462 | 266 | 13.02× | 3,462 / 3,449 / 3,464 | 281 / 263 / 266 |
| q05-local-supplier-volume | 31,731 | 322 | 98.54× | 31,691 / 31,950 / 31,731 | 327 / 320 / 322 |
| q10-returned-item-reporting | 2,532 | 331 | 7.65× | 2,515 / 2,595 / 2,532 | 331 / 338 / 325 |

Run `PINTAIL_BENCHMARK_BINARY=<binary> bun run benchmark/run-tpch.ts --profile sf1`
with the spill and memo variables below. A watcher outside the repository
raised the buffer pool on each harness MySQL container, because the harness
does not set it. Raw pass reports are
`storage-scan-qualification/rel-0.1.5-tpch-{baseline,candidate}-{1,2,3}.json`.

```sh
export PINTAIL_DISABLE_SETTLED_MEMO=1
export PINTAIL_QUERY_SPILL_LIMIT_BYTES=17179869184
export PINTAIL_GLOBAL_SPILL_LIMIT_BYTES=34359738368
PINTAIL_BENCHMARK_BINARY=/path/to/binary bun run benchmark/run-tpch.ts --profile sf1
```

Set `innodb_buffer_pool_size=4294967296` on the harness-created MySQL source
before the measured queries.

### Canonical eight-query benchmark

This is the same paired 20M run as in the
[Q05 requalification](q05-join-qualification.md#20m-paired-comparison-3), with
the same caveats: a shared docker host and one discarded out-of-disk
candidate attempt. Both runs used 20 million synthetic rows on the same
docker host (fingerprint `2c89ea59…`). Each database container was limited to
8 CPUs and 8 GiB, Pintail's query ceiling was 4 GiB, and each query ran two
warmups followed by 15 measured iterations. Both gates passed with exact
answers, and both engines reported zero concurrency errors.

Memo-disabled engine track:

| Query | v0.1.4 median ms | 0.1.5 median ms | v0.1.4 min ms | 0.1.5 min ms | Median speedup |
|---|---:|---:|---:|---:|---:|
| Q1: Full table count | 4.59 | 2.37 | 4.41 | 2.34 | 1.94× |
| Q2: Filtered count | 51.32 | 42.19 | 50.36 | 39.78 | 1.22× |
| Q3: Group by status | 132.28 | 182.99 | 127.29 | 164.43 | **0.72×** |
| Q4: Region × status breakdown | 160.28 | 188.55 | 145.99 | 168.01 | **0.85×** |
| Q5: Monthly revenue (2023) | 98.39 | 102.37 | 92.89 | 94.27 | 0.96× |
| Q6: Top 10 spenders | 448.47 | 477.44 | 438.88 | 457.46 | **0.94×** |
| Q7: Regional analytics | 410.91 | 432.56 | 395.11 | 392.69 | **0.95×** |
| Q8: Join users + orders | 376.18 | 309.63 | 353.08 | 259.99 | 1.21× |

**Q3 (+38.3% median, +29.2% minimum) and Q4 (+17.6% median, +15.1% minimum)
regressed between the releases.** Both are larger than the repository's ±10%
noise allowance, and the minimums moved with the medians. The release chain's
own benchmark of the same candidate tree measured the same direction. Q6
(+6.5% median, +4.2% minimum) and Q7 (+5.3% median, minimum unchanged) are
also slower by more than 5%. This storage change is not established as the
cause of any of these; the pair spans the whole release. The raw reports are
in the Q05 raw directory:
[baseline](q05-join-qualification/rel-0.1.5-eight-query-baseline.json) and
[candidate](q05-join-qualification/rel-0.1.5-eight-query-candidate.json).

### Release gate

The release chain banked the correctness gate separately; it was not re-run
here. The stable-profile run at `6bf9a853` passed all stages, including 1,908
oracle cases byte-exact against MySQL 8.4 and 7,015 E2E checks with 0
failures (29 warnings, 44 skipped) on MySQL 8.4 and 8.0. Commits after
`6bf9a853` up to the candidate only bank evidence.

### Deviations from the original procedure

- The pair compares the previous stable release with this release, not this
  change with its parent.
- The probes and Pintail ran on a 32-logical-CPU build host, and neither host
  was idle.
- The baseline probe sources are the `2dc08de1` versions, unmodified;
  the candidate's differ only in the range return type.
- A watcher outside the repository set the TPC-H buffer pool; it was confirmed
  on every pass.

## Historical: original change qualification (superseded)

This section records the change study at candidate
`2dc08de1c8f8901544a1e5748e74598faa163bc0` against baseline `a05e9e54`,
before the 0.1.5 requalification. Its numbers describe those revisions only.
It ran on an idle 16-logical-CPU measurement machine.

- Adversarial fixture: the same counters as the 0.1.5 table above in both arms,
  and answer digests identical to this requalification's.
- Uniform probes: text-all and text-selective scans ran 4.84× and 5.67×
  faster, narrow-last 1.98×, mixed-selective 1.47× and wide 1.05×;
  scan-bound SQL ran 1.26–1.51× faster and wide arithmetic 1.02×. Raw:
  `storage-scan-qualification/uniform-{scan,query}-{baseline,candidate}.txt`.
- TPC-H SF1: three alternating passes with 16 GiB/32 GiB spill. Medians
  changed by between −0.36% and +0.73%: q01 9,252 → 9,219 ms, q03
  5,395 → 5,421 ms, q05 47,791 → 47,793 ms, q10 3,985 → 4,014 ms. Raw:
  `storage-scan-qualification/tpch-{baseline,candidate}-{1,2,3}.json`.
- Eight-query engine track: the largest median slowdown was Q4 at 5.8%, and
  its minimum improved. Raw:
  `storage-scan-qualification/eight-query-{baseline,candidate}.json`. One
  earlier baseline attempt was discarded after a separate native benchmark
  started during its timed queries.
- The rc gate passed at `2dc08de1` ([report](storage-scan-rc.md)).

**Capacity disclosure (historical, still true of `v0.1.4`).** The unchanged
baseline failed Q05 with the default 1 GiB query spill quota. That
[failed result](storage-scan-qualification/tpch-baseline-default-quota.json)
remains banked. The
[Q05 spill disclosure](q05-join-qualification.md#historical-q05-spill-disclosure)
explains the later fix. The tested spill allowance does not measure peak
usage or the minimum quota required.

## Reproduction

Build `storage_adversarial_probe`, `storage_scan_probe` (pintail-store) and
`storage_query_probe` (pintail-exec) for both arms. If the baseline tree does
not have them, copy the example sources into a detached baseline checkout
before building. Keep the resulting executables separate. Seed with the
baseline, and run every baseline probe before any candidate probe:

```sh
baseline-adversarial DATA 20000000 baseline-answers
candidate-adversarial DATA 20000000 candidate-answers
for n in 0 1 2 3; do
  cmp "baseline-answers/case-$n.txt" "candidate-answers/case-$n.txt"
done
baseline-scan UNIFORM 20000000 --seed-only
PINTAIL_DISABLE_SETTLED_MEMO=1 baseline-scan UNIFORM 20000000
PINTAIL_DISABLE_SETTLED_MEMO=1 baseline-query UNIFORM 20000000
# then the candidate scan and query probes on the same UNIFORM directory
```

## Banked evidence and scope

The [machine-readable comparison](storage-scan-qualification.json) keeps the
0.1.8, 0.1.7, 0.1.6 and 0.1.5 requalifications under
`previous_requalifications` and the original study under `historical`. The raw
runs for this requalification carry the `rel-0.1.9-` prefix in
[the raw directory](storage-scan-qualification/), including the 20M reports,
and the earlier files remain. The freshness registry tracks this
qualification against the engine crates and the benchmark harness inputs.

The supported claim is narrow. Dense text-predicate scans decode half as many
blocks as before this change, and still do in 0.1.9. The sparse, nullable
fixture returns identical answers from `v0.1.8` and 0.1.9, with identical
block counters, in segment format 8 and in format 7, while most projected
blocks are skipped. 0.1.9 answers every TPC-H and 20M benchmark query
exactly. Against `v0.1.8` this study claims one change in
speed: `COUNT(*)` over HTTP, as the benchmark spells it, is slower by about
0.05 ms, in one of two runs beyond the limit of a rule fixed before the
measurement. It claims none for the uniform probes and none for the other
seven 20M queries, and its TPC-H passes say nothing about speed. Not settled
are Q2 over HTTP (3% and 5%, about 0.1 ms) and the mixed workload at 8 and 16
clients (5% and 7% fewer queries per second in one measurement, not in two
others).
