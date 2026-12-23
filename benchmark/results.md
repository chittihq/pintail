# Pintail analytical benchmark results

Measured 2026-12-23T06:27:53.212Z with 20,000,000 orders.

All engines run on the docker host under identical limits (8 CPUs, 8 GB);
pintail's per-query memory ceiling is 4 GiB inside its container.
Canonical queries: 15 measured runs after 2 warmups; ad-hoc queries: 5 distinct cold variants. MySQL baseline measured 2026-12-23T06:24:27.313Z.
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
| Q1: Full table count | 948 ms | 0.5 ms | 1896.0× | 1.2 ms | 4.3 ms | 8.60× | yes |
| Q2: Filtered count | 441.7 ms | 0.4 ms | 1104.3× | 10.2 ms | 10.9 ms | 27.25× | yes |
| Q3: Group by status | 43,019.7 ms | 0.9 ms | 47799.7× | 39.9 ms | 40.3 ms | 44.78× | yes |
| Q4: Region × status breakdown | 12,557.9 ms | 0.5 ms | 25115.8× | 66 ms | 68 ms | 136.00× | yes |
| Q5: Monthly revenue (2023) | 5,254 ms | 0.6 ms | 8756.7× | 25.9 ms | 26.9 ms | 44.83× | yes |
| Q6: Top 10 spenders | 1,305,236.1 ms | 1.3 ms | 1004027.8× | 71.2 ms | 66.4 ms | 51.08× | yes |
| Q7: Regional analytics | 108,582.3 ms | 1 ms | 108582.3× | 63.7 ms | 79 ms | 79.00× | yes |
| Q8: Join users + orders | 1,321,411.8 ms | 0.8 ms | 1651764.8× | 120.2 ms | 132.7 ms | 165.87× | yes |
| **Total** | **2,797,451.5 ms** | **6 ms** | **466241.9×** | **398.3 ms** | **428.5 ms** | **71.42×** | |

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
| 1 | 37.4 | 54 ms | 0 | 14.5 | 139 ms | 0 |
| 4 | 83.4 | 110 ms | 0 | 14.6 | 499 ms | 0 |
| 8 | 127.7 | 150 ms | 0 | 12.9 | 1200 ms | 0 |
| 16 | 232.6 | 167 ms | 0 | 12 | 3094 ms | 0 |

Per query at 16 clients (every level is in results.json):

| Query | Pintail median | Pintail p95 | Pintail done | CH median | CH p95 | CH done |
|---|---:|---:|---:|---:|---:|---:|
| Q2: Filtered count | 34 ms | 74 ms | 334 | 339 ms | 491 ms | 19 |
| Q3: Group by status | 55 ms | 106 ms | 334 | 786 ms | 1293 ms | 19 |
| Q4: Region × status breakdown | 66 ms | 111 ms | 334 | 1438 ms | 2078 ms | 19 |
| Q5: Monthly revenue (2023) | 61 ms | 105 ms | 334 | 603 ms | 801 ms | 19 |
| Q6: Top 10 spenders | 77 ms | 151 ms | 334 | 1409 ms | 2317 ms | 19 |
| Q7: Regional analytics | 115 ms | 202 ms | 334 | 1582 ms | 2515 ms | 19 |
| Q8: Join users + orders | 58 ms | 102 ms | 334 | 2998 ms | 3912 ms | 18 |

### Q1: Full table count

| Clients | Pintail /s | Pintail p95 | Pintail errors | CH /s | CH p95 | CH errors |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 1511.8 | 1 ms | 0 | 176.7 | 7 ms | 0 |
| 4 | 3291.4 | 2 ms | 0 | 342.7 | 38 ms | 0 |
| 8 | 5452 | 2 ms | 0 | 321.4 | 58 ms | 0 |
| 16 | 6226.4 | 4 ms | 0 | 347.3 | 79 ms | 0 |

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
| Q1: Full table count | 948 ms | 0.9 ms | 0.5 ms | 1.7 ms | 7.9 ms | 8.78× |
| Q2: Filtered count | 441.7 ms | 3.4 ms | 2.7 ms | 16.4 ms | 21.6 ms | 6.35× |
| Q3: Group by status | 43,019.7 ms | 13.2 ms | 14.5 ms | 52.7 ms | 50.8 ms | 3.85× |
| Q4: Region × status breakdown | 12,557.9 ms | 35.5 ms | 16 ms | 95.3 ms | 100 ms | 2.82× |
| Q5: Monthly revenue (2023) | 5,254 ms | 16.5 ms | 16.6 ms | 35 ms | 30.3 ms | 1.84× |
| Q6: Top 10 spenders | 1,305,236.1 ms | 37.7 ms | 28.7 ms | 72.7 ms | 77 ms | 2.04× |
| Q7: Regional analytics | 108,582.3 ms | 59 ms | 51 ms | 73.7 ms | 81.8 ms | 1.39× |
| Q8: Join users + orders | 1,321,411.8 ms | 19.3 ms | 20.9 ms | 131.9 ms | 140.2 ms | 7.26× |

## Novel queries (median of 5 memo-cold variants — RAW ENGINE SPEED)

Both engines execute every run here. This is the comparison that speaks
to execution performance.

Each row is the median of five distinct predicate variants, each run once
per engine with no warmup. Pintail therefore cannot replay an exact-result
memo entry. Excluded from the release-gate totals.

| Query | MySQL | Pintail | vs MySQL | CH MergeTree | CH RMT+FINAL | vs CH | Exact |
|---|---:|---:|---:|---:|---:|---:|:--|
| N1: Filtered count, novel constant | 813.5 ms | 1.4 ms | 581.1× | 35.4 ms | 34.3 ms | 24.50× | yes |
| N2: Group by region (novel group column) | 23,711.6 ms | 19.1 ms | 1241.4× | 64.2 ms | 66 ms | 3.46× | yes |
| N3: Monthly revenue, novel year | 14,427 ms | 16.2 ms | 890.6× | 32.5 ms | 39.6 ms | 2.44× | yes |
| N4: Regional analytics, novel range | 93,302.3 ms | 63.6 ms | 1467.0× | 119.7 ms | 97.6 ms | 1.53× | yes |

## Resources during measured runs

Peak container CPU (cumulative across 8 cores, so up to 800%) and peak
memory, sampled from one long-lived `docker stats` stream per container
at the daemon's own update cadence while each engine ran. MySQL shows
n/a when its cold baseline came from the cache.

| Query | Pintail CPU | Pintail mem | CH CPU | CH mem | MySQL CPU | MySQL mem |
|---|---:|---:|---:|---:|---:|---:|
| Q1: Full table count | n/a | n/a | n/a | n/a | 1% | 1,548 MB |
| Q2: Filtered count | n/a | n/a | n/a | n/a | 95% | 1,547 MB |
| Q3: Group by status | n/a | n/a | 74% | 311 MB | 75% | 1,549 MB |
| Q4: Region × status breakdown | n/a | n/a | 564% | 360 MB | 108% | 1,561 MB |
| Q5: Monthly revenue (2023) | n/a | n/a | 245% | 334 MB | 120% | 1,561 MB |
| Q6: Top 10 spenders | n/a | n/a | 562% | 655 MB | 54% | 1,563 MB |
| Q7: Regional analytics | 0% | 303 MB | 396% | 488 MB | 64% | 1,563 MB |
| Q8: Join users + orders | n/a | n/a | 619% | 688 MB | 35% | 1,717 MB |

