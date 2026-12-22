# Selective point-lookup shapes on large tables (2026-12-21)

Five statement shapes that a deployed release saw end in "query execution was
interrupted after max_execution_time elapsed", reproduced on an invented
schema and timed against MySQL 8.4. Each is a selective lookup that MySQL
serves from a secondary index. The interruption diagnostics
(`wire query interrupted ...`, see `crates/pintail-wire/src/interruption.rs`)
were used to say where Pintail's time goes.

## Setup

- One 8-vCPU box (`/proc/cpuinfo`: AMD EPYC, KVM), MySQL 8.4 in docker
  (4 GB buffer pool, ROW binlog, MINIMAL metadata) and a native release
  Pintail on the same box, `PINTAIL_DISABLE_SETTLED_MEMO=1`. Pintail mirrored
  the source by snapshot (9 s) and CDC.
- Invented schema, rows: `events` 4M (`ref_id`, `action` from 120 labels,
  `actor_id`, `created_at`), `call_log` 3M (`from_num`, `to_num` text),
  `messages` 4M (`customer_num` text, `created_at`), `page_views` 3M
  (`domain` from 200, `path` from 300, `visitor_id`, `created_at`),
  `accounts` 200k (`phone`, `alt_phone`, `region_id` from 500). MySQL has
  the secondary indexes a deployment would: `(ref_id, action)`,
  `from_num`, `to_num`, `(customer_num, created_at)`, `(domain, created_at)`,
  `phone`, `region_id`.
- Every statement runs as a prepared statement (mysql2 `execute`), the
  parameters bound as the client sends them, text included. Three runs per
  engine, MySQL and Pintail interleaved, wall time at the client; every
  answer compared with MySQL's (all exact).

Shapes:

- **a** `SELECT COUNT(*) FROM (SELECT id FROM events WHERE ref_id = ? AND action IN (<40 literals>) AND created_at >= ? AND actor_id >= ?) t`
- **b** `SELECT id FROM call_log WHERE from_num = (SELECT phone FROM accounts WHERE id = ?) OR to_num = (SELECT alt_phone FROM accounts WHERE id = ?) ORDER BY id`
- **c** `SELECT id, body, created_at FROM messages WHERE customer_num = ? ORDER BY created_at, id LIMIT ? OFFSET ?`
- **d** `SELECT COUNT(DISTINCT id) FROM page_views WHERE domain IN (?) AND created_at BETWEEN ? AND ? AND path IN (?, ?)`
- **e** `SELECT m.customer_num, ANY_VALUE(a.name), MAX(m.created_at) FROM messages m JOIN accounts a ON a.phone = m.customer_num WHERE a.region_id = ? GROUP BY m.customer_num ORDER BY m.customer_num`

## Before and after

Milliseconds, three consecutive runs; the first run after a server start
reads cold blocks. "before" is dev at the start of the wave, "after" is
with the scalar-subquery sink and the LIMIT-parameter fix. b was measured
in four interleaved rounds (head, fix, head, fix).

| shape | MySQL | Pintail before | Pintail after |
|---|---|---|---|
| a | 8.4 / 1.5 / 1.6 | 68.7 / 4.4 / 3.7 | 97.5 / 5.3 / 4.2, then 6.8 / 4.8 / 4.8 |
| b | 1.0 - 5.8 | 437 / 425 / 437; 419 / 406 / 522; 414 / 390 / 390 | 104 / 90 / 84; 103 / 109 / 93 |
| c (LIMIT, OFFSET bound as text) | 2.3 / 0.9 / 0.6 | error: `invalid LIMIT value '10'` | 148 / 2.4 / 1.8; 156 / 4.0 / 2.2 |
| c (LIMIT, OFFSET as literals) | 3.9 / 1.4 / 0.8 | 242 / 4.6 / 2.5 | not re-measured |
| d | 13.3 / 13.1 / 12.9 | 22.2 / 4.5 / 7.4 | 28.5 / 3.9 / 3.5, then 3.5 / 3.2 / 2.6 |
| e | 11.9 / 7.2 / 7.2 | 22.8 / 20.3 / 22.2 | 20.1 / 16.9 / 19.2 |

Variants of b, plain text, warm (Pintail before / Pintail after / MySQL):

| variant | before | after | MySQL |
|---|---|---|---|
| `from_num = '<literal>'` | 1.0 - 1.5 | 0.7 - 1.3 | 0.3 - 0.6 |
| `to_num = '<literal>'` | 0.8 - 1.3 | not re-measured | 0.4 |
| `from_num = '<literal>' OR to_num = '<literal>'` | 89 - 105 | 80 - 94 | 0.9 - 1.0 |
| `from_num = (SELECT ...)` | 189 - 198 | 0.7 - 2.6 | 0.2 - 1.3 |
| `from_num = (SELECT ...) OR to_num = (SELECT ...)` | 382 - 391 | 86 - 95 | 0.9 - 1.4 |

## Where the time goes (interruption payloads)

Each shape was also run once under a `max_execution_time` below its
measured time, and the warn line read back. Times are executor self time.

- **a**: scan 2.6 ms of a 2 ms limit, 24 rows; the scan read 300 of 4,250
  blocks (3,950 skipped). Warm it is 4-5 ms against MySQL's 1.5 ms; the
  first run's 70-100 ms is cold blocks, which MySQL's warm buffer pool does
  not pay.
- **b, before**: filter 180.6 ms, scan 34.6 ms, 1,393,216 rows scanned by
  the 213 ms limit: the comparison with each subquery was a filter over
  every row, because the optimizer cannot push `col = (SELECT ...)` into
  the scan. Fixed (below).
- **b, after**: the filter is gone (a new plan fingerprint); scan 87.6 ms,
  0 rows out yet at a 75 ms limit, 415 of 1,698 blocks read. What is left
  is the OR across two text columns (finding 1).
- **c**: scan 1.2 ms at a 1 ms limit, 68 of 3,200 blocks read. Warm it
  matches MySQL; the first run after a start is 150-265 ms of cold blocks.
  With LIMIT and OFFSET bound as text it failed outright (fixed below).
- **d**: scan 2.1 ms, 2 of 15 segments and 192 of 1,024 blocks read.
  Pintail is faster than MySQL warm (3 ms against 8-13 ms).
- **e**: at a 17 ms limit: scan 8.4 ms, aggregate 6.8 ms, join 1.4 ms;
  the join produced 8,000 rows, the `accounts` scan read all 42 of its
  blocks (`region_id` values are spread through every block) and the
  `messages` scan 506 of 1,856. 17-21 ms against MySQL's 6-8 ms
  (finding 2).

## Fixed in this wave

1. **Scalar-subquery comparisons now reach the scan.** Execution resolves
   uncorrelated subqueries before it builds the operators; a filter straight
   over a scan whose conjuncts become literal comparisons hands them to the
   scan by the optimizer's own pushdown rule. b: 390-520 ms to 84-109 ms;
   `from_num = (SELECT ...)` alone: 190 ms to the literal's 1-2 ms.
2. **A text LIMIT/OFFSET parameter holding a count is read as the count**,
   as MySQL reads it. c with text-bound paging parameters: error to 2-4 ms.

## Findings, not fixed

1. **An OR of equalities on two different text columns does not use the
   side index.** Each equality alone is a side-index lookup (1-1.5 ms on
   3M rows); the OR is evaluated over every candidate block (~85-110 ms),
   60-100x MySQL, which merges the two index lookups. A scan takes one
   `IndexLookup` on one column. Proposed approach: when every disjunct of
   an OR conjunct is an equality or `IN` on a column the side index can
   answer, give the scan a union lookup (one probe per disjunct), take the
   union of the candidate row ranges per segment, and evaluate the whole
   OR over those candidates only, so the answer is exact by construction.
   Expected cost: the sum of the single lookups, a few milliseconds.
   Done since: [or-index-union.md](or-index-union.md).
2. **A small grouped join pays for a whole-table dimension scan and a
   slow small aggregate.** e reads every block of the 200k-row `accounts`
   table for 400 matching rows (an integer equality on a column whose
   values are spread through every block skips nothing), and its
   aggregate spends 6.8 ms on 8,000 rows into 400 groups (text group key,
   `ANY_VALUE` of text, `MAX` of a datetime). Proposed: let the side
   index answer an integer equality on the build side's filter as it does
   text, and profile the aggregate's per-row text path before designing.
   2-3x MySQL; not a timeout risk on its own.
3. **Cold blocks dominate a first run.** a and c take 70-265 ms on their
   first run after a server start against 2-5 ms warm. A timeout set close
   to the warm time will trip on a cold replica; the payload's
   blocks-read count and a phase that is all `interrupted` scan time are
   the signature.
