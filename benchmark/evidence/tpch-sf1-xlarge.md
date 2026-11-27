# TPC-H at SF1 on xlarge, before and after phase 1

The four queries of `benchmark/workloads/tpch-v1/queries/` (Q1, Q3, Q5,
Q10) at scale factor 1 (6,000,749 line items), measured on the 16-vCPU box
size that stable releases bank their numbers on.

- before: `ce534f86`, dev just before phase 1
- after: `713debf5`, 0.1.8-rc5 plus the nuxt 4.6.4 bump: decimal unit
  chains and shared subtrees, the wide-decimal packed fold, computed
  projections on fused-round workers and the chunked memtable

## Method

- An xlarge box (16 vCPU, 32 GB), `/dev/kvm` present. `/proc/cpuinfo`
  reports the model name as `AMD EPYC`, family 26, model 68 (Zen 5).
- Release builds of each commit, each in its own target directory.
- One server per arm, each on its own copy of the same SF1 replica
  (snapshotted earlier from the MySQL source, one replica copied twice),
  `PINTAIL_DISABLE_SETTLED_MEMO=1`, `PINTAIL_COMPACTION_INPUT_ROWS=1`,
  `PINTAIL_QUERY_MEMORY_LIMIT_BYTES` 4 GiB. Both arms were idle (under 40
  CPU-ms per 2 s) before the first query.
- MySQL 8.4.11 in a container on the same box with the harness's flags
  and its default 128 MiB buffer pool, which is how `run-tpch.ts` runs it.
- One warm-up pass, which also took MySQL's answers as the reference.
  Then nine cycles: each query once on MySQL, once on each arm, the order
  of the three rotating every cycle. Pintail is timed through
  `POST /api/query` (wall from the client, process CPU from
  `/proc/<pid>/stat`); MySQL through one text-protocol connection.
- Parameters are the manifest's (`workload.ts`).

## Results

Nine runs per engine per query, wall milliseconds.

| Query | MySQL 8.4 median (min-max) | before median (min-max) | after median (min-max) | CPU ms before / after | after vs before | after vs MySQL |
|---|---:|---:|---:|---:|---:|---:|
| q01-pricing-summary | 5,907 (5,550-7,852) | 3,353 (3,177-3,762) | 136 (122-192) | 5,900 / 1,760 | 24.7x | 43x |
| q03-shipping-priority | 51,304 (49,320-67,002) | 109 (77-173) | 89 (67-148) | 520 / 490 | 1.2x | 576x |
| q05-local-supplier-volume | 38,897 (34,631-56,415) | 277 (164-326) | 247 (149-403) | 570 / 530 | 1.1x | 157x |
| q10-returned-item-reporting | 5,837 (5,399-8,854) | 282 (227-421) | 269 (151-408) | 720 / 670 | 1.05x | 22x |

Q1 is the query phase 1 aimed at. Its time went from 3.35 s to 136 ms, and
process CPU fell to 30% of before, so the gain is not only spreading the
same work across more threads. The join queries Q3, Q5 and Q10 moved by
less than their min-max spread and are unchanged within noise on this box.

## Correctness

Every answer from both arms, in the warm-up and in all nine cycles, was
compared with MySQL's text-protocol bytes for every cell (row order
included): no mismatch on any of 80 answers. DECIMAL cells came back
from Pintail as strings, with the same scale and rounding as MySQL's;
the only cells Pintail sent as JSON numbers were integer columns
(`COUNT(*)`, keys, `o_shippriority`), compared by their decimal text.
