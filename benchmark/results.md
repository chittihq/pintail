# Pintail analytical benchmark results

Measured 2026-12-29T05:55:45.512Z with 20,000,000 orders.

All engines run on the docker host under identical limits (8 CPUs, 8 GB);
pintail's per-query memory ceiling is 4 GiB inside its container.
Canonical queries: 15 measured runs after 2 warmups; ad-hoc queries: 5 distinct cold variants. MySQL baseline measured 2026-12-29T05:52:18.070Z.
CH RMT+FINAL = ReplacingMergeTree read with `final = 1` — ClickHouse doing
pintail's always-correct merge-on-read duty. It is charged WITHOUT a live
update tail (the snapshot is fully merged before the timed queries), so it
is a lower bound on ClickHouse's merge-on-read cost; issue #31 tracks the
phase that keeps writes flowing while the queries run.

NOT like for like: the canonical table is served from pintail's settled
aggregate memo, while ClickHouse's query cache is off and it executes every
run. It is not a cache-against-cache comparison (ClickHouse's query cache
would also answer a repeat) and not a measure of engine speed. The
engine-speed comparison is the memo-off track, where both engines execute.

> Historical evidence warning: the 2026-08-11 run banked by `de974db` is
> withdrawn. Pintail minima regressed on Q1/Q3 while unchanged MySQL and
> ClickHouse controls did not, so the repository's host-noise rule did not apply.
> The current artifact supersedes it; the harness now rejects that signature.

## Repeated queries (memo-served — dashboard refresh cost, not engine speed)

| Query | MySQL | Pintail (memo) | vs MySQL | CH MergeTree | CH RMT+FINAL | vs CH | Exact |
|---|---:|---:|---:|---:|---:|---:|:--|
| Q1: Full table count | 942.1 ms | 0.8 ms | 1177.6× | 1.5 ms | 5.9 ms | 7.38× | yes |
| Q2: Filtered count | 469 ms | 1.1 ms | 426.4× | 15.9 ms | 14.6 ms | 13.27× | yes |
| Q3: Group by status | 41,610.4 ms | 1.6 ms | 26006.5× | 53.1 ms | 48.3 ms | 30.19× | yes |
| Q4: Region × status breakdown | 13,237.5 ms | 1.2 ms | 11031.3× | 85.1 ms | 97 ms | 80.83× | yes |
| Q5: Monthly revenue (2023) | 7,246.1 ms | 1.7 ms | 4262.4× | 36.2 ms | 34.4 ms | 20.24× | yes |
| Q6: Top 10 spenders | 1,453,031.3 ms | 1.5 ms | 968687.5× | 114.4 ms | 118.3 ms | 78.87× | yes |
| Q7: Regional analytics | 83,502.3 ms | 0.8 ms | 104377.9× | 76.5 ms | 84 ms | 105.00× | yes |
| Q8: Join users + orders | 1,449,157.5 ms | 0.7 ms | 2070225.0× | 115.1 ms | 128.6 ms | 183.71× | yes |
| **Total** | **3,049,196.2 ms** | **9.4 ms** | **324382.6×** | **497.8 ms** | **531.1 ms** | **56.50×** | |

Memo-dashboard release gate: PASS (required ≥50× and exact results; not an engine-speed gate).

## Concurrency (memo disabled — both engines executing)

One client measures an engine at rest. This is the shape a server
actually meets, and where admission, memory accounting and lock
contention appear. Throughput and p95 together: throughput alone can
rise while the slowest decile becomes unusable, and a flat p95 can
hide an engine that has stopped accepting work. The mixed workload
round-robins Q2 through Q8 per call across all clients, so no client
is pinned to one shape; the single-query row is the full-table count
alone, the cheapest shape, kept as a ceiling on request rate.

### mixed Q2–Q8

| Clients | Pintail /s | Pintail p95 | Pintail errors | CH /s | CH p95 | CH errors |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 22.2 | 103 ms | 0 | 8.7 | 239 ms | 0 |
| 4 | 30.1 | 289 ms | 0 | 5.8 | 1296 ms | 0 |
| 8 | 48.9 | 348 ms | 0 | 5.1 | 2978 ms | 0 |
| 16 | 79.5 | 445 ms | 0 | 4.8 | 8022 ms | 0 |

Per query at 16 clients (every level is in results.json):

| Query | Pintail median | Pintail p95 | Pintail done | CH median | CH p95 | CH done |
|---|---:|---:|---:|---:|---:|---:|
| Q2: Filtered count | 106 ms | 206 ms | 115 | 906 ms | 1583 ms | 9 |
| Q3: Group by status | 183 ms | 306 ms | 115 | 1585 ms | 2354 ms | 9 |
| Q4: Region × status breakdown | 206 ms | 363 ms | 115 | 3709 ms | 5015 ms | 8 |
| Q5: Monthly revenue (2023) | 177 ms | 315 ms | 115 | 1302 ms | 1712 ms | 8 |
| Q6: Top 10 spenders | 251 ms | 458 ms | 115 | 3826 ms | 5929 ms | 8 |
| Q7: Regional analytics | 335 ms | 546 ms | 115 | 3768 ms | 5279 ms | 8 |
| Q8: Join users + orders | 174 ms | 300 ms | 115 | 7155 ms | 10822 ms | 8 |

### Q1: Full table count

| Clients | Pintail /s | Pintail p95 | Pintail errors | CH /s | CH p95 | CH errors |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 516.7 | 3 ms | 0 | 90.7 | 16 ms | 0 |
| 4 | 752.8 | 12 ms | 0 | 178.1 | 36 ms | 0 |
| 8 | 653.2 | 30 ms | 0 | 184 | 71 ms | 0 |
| 16 | 788.7 | 51 ms | 0 | 176.8 | 144 ms | 0 |

## Engine speed (memo DISABLED — both engines execute)

The canonical queries against a pintail restarted with its settled
aggregate memo off, on the same replica. This is the like-for-like
comparison: the table at the top measures a cache hit against
ClickHouse's execution, which is a different question.

Pintail (wire) reaches the same query over Pintail's MySQL wire
protocol - the path a BI tool actually uses - timed beside the
HTTP call, not instead of it; the gap between the two is HTTP's
own fixed cost (auth, JSON, connection setup).

| Query | MySQL | Pintail (no memo) | Pintail (wire) | CH MergeTree | CH RMT+FINAL | vs CH |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | 942.1 ms | 3.3 ms | 0.9 ms | 3.2 ms | 12.3 ms | 3.73× |
| Q2: Filtered count | 469 ms | 8 ms | 6 ms | 20.5 ms | 19.5 ms | 2.44× |
| Q3: Group by status | 41,610.4 ms | 23.9 ms | 21.5 ms | 64.9 ms | 57.8 ms | 2.42× |
| Q4: Region × status breakdown | 13,237.5 ms | 28.1 ms | 27.3 ms | 115 ms | 106.5 ms | 3.79× |
| Q5: Monthly revenue (2023) | 7,246.1 ms | 22.3 ms | 24.1 ms | 36 ms | 34.1 ms | 1.53× |
| Q6: Top 10 spenders | 1,453,031.3 ms | 50.4 ms | 63.5 ms | 149.1 ms | 163.3 ms | 3.24× |
| Q7: Regional analytics | 83,502.3 ms | 101.2 ms | 82.6 ms | 113.1 ms | 119.2 ms | 1.18× |
| Q8: Join users + orders | 1,449,157.5 ms | 34.7 ms | 32.2 ms | 232.8 ms | 233.6 ms | 6.73× |

## Novel queries (median of 5 memo-cold variants — RAW ENGINE SPEED)

Both engines execute every run here. This is the comparison that speaks
to execution performance.

Each row is the median of five distinct predicate variants, each run once
per engine with no warmup. Pintail therefore cannot replay an exact-result
memo entry. Excluded from the release-gate totals.

| Query | MySQL | Pintail | vs MySQL | CH MergeTree | CH RMT+FINAL | vs CH | Exact |
|---|---:|---:|---:|---:|---:|---:|:--|
| N1: Filtered count, novel constant | 697.1 ms | 1.1 ms | 633.7× | 33.4 ms | 30.5 ms | 27.73× | yes |
| N2: Group by region (novel group column) | 15,228.5 ms | 23 ms | 662.1× | 64.1 ms | 56.3 ms | 2.45× | yes |
| N3: Monthly revenue, novel year | 19,042.3 ms | 23.1 ms | 824.3× | 39.5 ms | 39.6 ms | 1.71× | yes |
| N4: Regional analytics, novel range | 105,026 ms | 67 ms | 1567.6× | 103.8 ms | 113.6 ms | 1.70× | yes |

## Resources during measured runs

Peak container CPU (cumulative across 8 cores, so up to 800%) and peak
memory, sampled from one long-lived `docker stats` stream per container
at the daemon's own update cadence while each engine ran. MySQL shows
n/a when its cold baseline came from the cache.

| Query | Pintail CPU | Pintail mem | CH CPU | CH mem | MySQL CPU | MySQL mem |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | n/a | n/a | n/a | n/a | 2% | 1,552 MB |
| Q2: Filtered count | n/a | n/a | 6% | 361 MB | 94% | 1,551 MB |
| Q3: Group by status | n/a | n/a | 129% | 389 MB | 76% | 1,554 MB |
| Q4: Region × status breakdown | n/a | n/a | 556% | 438 MB | 115% | 1,566 MB |
| Q5: Monthly revenue (2023) | n/a | n/a | 303% | 420 MB | 124% | 1,566 MB |
| Q6: Top 10 spenders | n/a | n/a | 592% | 626 MB | 33% | 1,573 MB |
| Q7: Regional analytics | n/a | n/a | 378% | 529 MB | 53% | 1,573 MB |
| Q8: Join users + orders | n/a | n/a | 593% | 664 MB | 33% | 1,726 MB |

