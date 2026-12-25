# Pintail analytical benchmark results

Measured 2026-12-25T02:35:45.922Z with 20,000,000 orders.

All engines run on the docker host under identical limits (8 CPUs, 8 GB);
pintail's per-query memory ceiling is 4 GiB inside its container.
Canonical queries: 15 measured runs after 2 warmups; ad-hoc queries: 5 distinct cold variants. MySQL baseline measured 2026-12-25T02:32:34.035Z.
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
| Q1: Full table count | 834.9 ms | 3.5 ms | 238.5× | 4.8 ms | 14.8 ms | 4.23× | yes |
| Q2: Filtered count | 538.5 ms | 1.6 ms | 336.6× | 18.7 ms | 18.4 ms | 11.50× | yes |
| Q3: Group by status | 36,590.4 ms | 2.8 ms | 13068.0× | 60 ms | 53 ms | 18.93× | yes |
| Q4: Region × status breakdown | 10,460.9 ms | 2.3 ms | 4548.2× | 104.2 ms | 112.4 ms | 48.87× | yes |
| Q5: Monthly revenue (2023) | 5,978 ms | 1.8 ms | 3321.1× | 37.8 ms | 40.3 ms | 22.39× | yes |
| Q6: Top 10 spenders | 1,167,062.6 ms | 1.7 ms | 686507.4× | 149.7 ms | 123.2 ms | 72.47× | yes |
| Q7: Regional analytics | 116,307 ms | 1.9 ms | 61214.2× | 109.9 ms | 113.8 ms | 59.89× | yes |
| Q8: Join users + orders | 2,207,656 ms | 2 ms | 1103828.0× | 209.8 ms | 188.7 ms | 94.35× | yes |
| **Total** | **3,545,428.3 ms** | **17.6 ms** | **201444.8×** | **694.9 ms** | **664.6 ms** | **37.76×** | |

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
| 1 | 24.9 | 110 ms | 0 | 8.3 | 278 ms | 0 |
| 4 | 43.8 | 212 ms | 0 | 7.4 | 1058 ms | 0 |
| 8 | 47.9 | 365 ms | 0 | 6.2 | 2751 ms | 0 |
| 16 | 94.2 | 375 ms | 0 | 5.1 | 7468 ms | 0 |

Per query at 16 clients (every level is in results.json):

| Query | Pintail median | Pintail p95 | Pintail done | CH median | CH p95 | CH done |
|---|---:|---:|---:|---:|---:|---:|
| Q2: Filtered count | 94 ms | 194 ms | 138 | 494 ms | 1084 ms | 9 |
| Q3: Group by status | 151 ms | 273 ms | 138 | 1530 ms | 2304 ms | 9 |
| Q4: Region × status breakdown | 179 ms | 294 ms | 138 | 2760 ms | 3647 ms | 9 |
| Q5: Monthly revenue (2023) | 159 ms | 280 ms | 138 | 1385 ms | 2669 ms | 9 |
| Q6: Top 10 spenders | 197 ms | 367 ms | 138 | 3729 ms | 7468 ms | 9 |
| Q7: Regional analytics | 274 ms | 483 ms | 138 | 3361 ms | 5022 ms | 9 |
| Q8: Join users + orders | 148 ms | 252 ms | 138 | 7145 ms | 8177 ms | 9 |

### Q1: Full table count

| Clients | Pintail /s | Pintail p95 | Pintail errors | CH /s | CH p95 | CH errors |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 843.2 | 2 ms | 0 | 107.2 | 14 ms | 0 |
| 4 | 1022.9 | 8 ms | 0 | 157.9 | 44 ms | 0 |
| 8 | 905.3 | 28 ms | 0 | 219.8 | 70 ms | 0 |
| 16 | 3367.1 | 10 ms | 0 | 273.4 | 93 ms | 0 |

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
| Q1: Full table count | 834.9 ms | 0.6 ms | 0.3 ms | 1 ms | 4.7 ms | 7.83× |
| Q2: Filtered count | 538.5 ms | 2.6 ms | 2.1 ms | 12.4 ms | 12.9 ms | 4.96× |
| Q3: Group by status | 36,590.4 ms | 12.3 ms | 13.2 ms | 40.6 ms | 42.4 ms | 3.45× |
| Q4: Region × status breakdown | 10,460.9 ms | 16.8 ms | 17.6 ms | 75.5 ms | 73.1 ms | 4.35× |
| Q5: Monthly revenue (2023) | 5,978 ms | 23.3 ms | 15.2 ms | 28.4 ms | 33.9 ms | 1.45× |
| Q6: Top 10 spenders | 1,167,062.6 ms | 30.5 ms | 31.6 ms | 71.3 ms | 65.9 ms | 2.16× |
| Q7: Regional analytics | 116,307 ms | 69 ms | 47.1 ms | 68.5 ms | 89.4 ms | 1.30× |
| Q8: Join users + orders | 2,207,656 ms | 19.5 ms | 21.1 ms | 185.2 ms | 147.6 ms | 7.57× |

## Novel queries (median of 5 memo-cold variants — RAW ENGINE SPEED)

Both engines execute every run here. This is the comparison that speaks
to execution performance.

Each row is the median of five distinct predicate variants, each run once
per engine with no warmup. Pintail therefore cannot replay an exact-result
memo entry. Excluded from the release-gate totals.

| Query | MySQL | Pintail | vs MySQL | CH MergeTree | CH RMT+FINAL | vs CH | Exact |
|---|---:|---:|---:|---:|---:|---:|:--|
| N1: Filtered count, novel constant | 1,172.9 ms | 6.2 ms | 189.2× | 63.4 ms | 51.1 ms | 8.24× | yes |
| N2: Group by region (novel group column) | 11,130.6 ms | 50.6 ms | 220.0× | 84.4 ms | 75.8 ms | 1.50× | yes |
| N3: Monthly revenue, novel year | 13,089.4 ms | 20.6 ms | 635.4× | 35.3 ms | 39.5 ms | 1.92× | yes |
| N4: Regional analytics, novel range | 93,251.5 ms | 52.3 ms | 1783.0× | 65.8 ms | 69.1 ms | 1.32× | yes |

## Resources during measured runs

Peak container CPU (cumulative across 8 cores, so up to 800%) and peak
memory, sampled from one long-lived `docker stats` stream per container
at the daemon's own update cadence while each engine ran. MySQL shows
n/a when its cold baseline came from the cache.

| Query | Pintail CPU | Pintail mem | CH CPU | CH mem | MySQL CPU | MySQL mem |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | n/a | n/a | 7% | 513 MB | n/a | n/a |
| Q2: Filtered count | n/a | n/a | n/a | n/a | n/a | n/a |
| Q3: Group by status | n/a | n/a | 430% | 553 MB | n/a | n/a |
| Q4: Region × status breakdown | n/a | n/a | 571% | 692 MB | n/a | n/a |
| Q5: Monthly revenue (2023) | n/a | n/a | 454% | 584 MB | n/a | n/a |
| Q6: Top 10 spenders | n/a | n/a | 600% | 754 MB | n/a | n/a |
| Q7: Regional analytics | n/a | n/a | 600% | 704 MB | n/a | n/a |
| Q8: Join users + orders | n/a | n/a | 603% | 770 MB | n/a | n/a |

