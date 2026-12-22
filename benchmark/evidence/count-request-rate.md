# Is 0.1.8 slower than 0.1.7 on trivial statements? (2026-12-22)

The benchmark's concurrency section read 6,986 requests/s for `COUNT(*)` at
16 clients on a 0.1.8 candidate, against 10,728/s banked for 0.1.7 (8
clients: 6,123 against 8,952). The two numbers came from different boxes.

**Measured side by side, the candidate is not slower.** On two boxes its
server CPU per request is within the spread of 0.1.7's, and no limit added
since 0.1.7 was reached. Neither box came near 7,000 requests/s over HTTP,
so an effect that needs a higher rate is not excluded.

## Server CPU per request

Released images against an image of the candidate built by the same
profile-guided recipe, 1M-row table, result memo off, 8 CPUs and 8 GB per
server. All servers ran at once; short bursts of a fixed count, in random
order, 25 cycles (20 on the second box). The boxes lost 12% and 5% of their
CPU to other guests, which moves rates far more than CPU per request.

Median microseconds per request, median requests/s in brackets. 8 vCPUs,
AMD EPYC:

| | 0.1.7 | 0.1.8-rc4 | 0.1.8-rc5 | candidate |
|---|---|---|---|---|
| HTTP, 1 client | 763 (1,408) | 735 (1,437) | 741 (1,492) | 717 (1,444) |
| HTTP, 8 | 1,238 (3,332) | 1,238 (3,373) | 1,127 (3,665) | 1,199 (3,610) |
| HTTP, 16 | 1,315 (3,804) | 1,230 (4,172) | 1,529 (3,545) | 1,266 (4,083) |
| wire, 1 | 126 (6,020) | 119 (6,314) | 133 (5,292) | 122 (6,132) |
| wire, 16 | 67 (41,727) | 61 (44,431) | 65 (39,944) | 66 (41,047) |
| wire, 16, with a time limit | 67 (40,005) | 65 (40,009) | 64 (44,425) | 64 (42,179) |

The quartiles of a row spread by 15 to 50%.

16 vCPUs, AMD EPYC 9555P, wire, without and with `max_execution_time`:

| | 0.1.7 | candidate |
|---|---|---|
| `COUNT(*)`, 1 client | 171 / 169 | 149 / 150 |
| `COUNT(*)`, 8 | 92 / 84 | 87 / 93 |
| `COUNT(*)`, 16 | 91 / 91 | 86 / 90 |
| grouped scan, 4 | 21,581 / 21,028 | 22,546 / 21,638 |
| grouped scan, 16 | 5,478 / 5,350 | 5,801 / 5,615 |

So recording a limited statement's operators costs nothing measurable here.
The grouped scan uses 3 to 6% more CPU than 0.1.7 and answers about half as
many requests again per second. At 16 clients identical scans probably
shared executions, since each cost a quarter of the CPU.

## The benchmark's own loop

`benchmark/run.ts` at 1M rows on the 16-vCPU box, in the order run. It
drives `COUNT(*)` over HTTP `/api/query`, which sets no time limit.
Requests/s:

| | 1 client | 8 | 16 |
|---|---|---|---|
| 0.1.7 | 699 | 3,944 | 3,368 |
| candidate | 413 | 472 | 2,522 |
| candidate | 916 | 1,642 | 4,971 |
| 0.1.7 | 997 | 2,859 | 4,279 |
| 0.1.8-rc4 | 1,171 | 3,896 | 4,403 |

Other guests took 4 to 20% of the CPU, and most during the first candidate
run, where ClickHouse's rates fell as well. One version differs from itself
by up to three and a half times, so this loop cannot settle the question on
such a box.

## The audit queue

Every HTTP query writes an audit row through one writer. Since 0.1.8-rc1 a
request waits when 32 MiB of rows are queued; 0.1.7 let the queue grow. That
could have capped the rate at the writer's speed. Sixteen clients for 60 s,
two runs, 16-vCPU box, requests/s:

| | first run | second run |
|---|---|---|
| 0.1.7 | 4,111 | 1,833 |
| 0.1.8-rc4 | 3,377 | 1,556 |
| candidate, 32 MiB | 3,852 | 2,235 |
| candidate, 4 GB | 2,916 | 3,230 |

It was not the cause here: no request ever waited for room, the writer kept
up in every version (0.1.7 included), and server memory stayed between 46
and 66 MB. The highest rate seen was about 5,800/s.

## What would settle the banked numbers

Both images on one box of the kind the banked number came from, with no
other guest taking CPU time, in alternating order.
